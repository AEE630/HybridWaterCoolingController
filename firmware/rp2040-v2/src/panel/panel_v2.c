#include "panel_v2.h"

#if HWCC_V2_ENABLE_LCD
#include "boards/pico_v2.h"

#include <hardware/spi.h>
#if V2_LCD_DMA
#include <hardware/dma.h>
#endif
#include <pico/stdlib.h>
#include <stdio.h>
#include <string.h>

enum { WIDTH = 428, HEIGHT = 142, Y_OFFSET = 14, ROWS = 7, COLUMNS = 35, ROW_HEIGHT = 20 };
enum { LEFT_MARGIN = 4, CELL_WIDTH = 12, GLYPH_TOP = 3, GLYPH_HEIGHT = 14, REFRESH_MS = 200 };
_Static_assert(LEFT_MARGIN + COLUMNS * CELL_WIDTH <= WIDTH && ROWS * ROW_HEIGHT <= HEIGHT,
               "text grid must fit the LCD and a full-width transfer");
enum { RESET_HIGH, RESET_LOW, RESET_RECOVERY, REGISTERS, WAKE, SHOW, DRAW };

typedef struct {
    uint8_t command;
    uint8_t count;
    uint8_t values[4];
} lcd_command_t;

static const lcd_command_t init_commands[] = {
#include "nv3007_init.inc"
};

#if HWCC_V2_ENABLE_EC11
enum { VIEW_STATUS, VIEW_ALARMS, LOCAL_MANUAL, BOARD_AUTO, STOP, CLEAR_OCP, START, MENU_COUNT };

typedef struct {
    unsigned pin_a, pin_b, pin_button;
    uint8_t ab;
    int8_t transition_count;
    bool last_sample;
    bool stable;
    uint32_t changed_ms;
} encoder_t;

typedef struct { int delta; bool pressed; } encoder_event_t;

static encoder_t nav = {.pin_a = V2_PIN_NAV_A, .pin_b = V2_PIN_NAV_B, .pin_button = V2_PIN_NAV_SW};
static encoder_t adjust = {.pin_a = V2_PIN_ADJUST_A, .pin_b = V2_PIN_ADJUST_B, .pin_button = V2_PIN_ADJUST_SW};
#define PIN_BIT(pin) (UINT32_C(1) << (pin))
#define NAV_INPUTS (PIN_BIT(V2_PIN_NAV_A) | PIN_BIT(V2_PIN_NAV_B) | PIN_BIT(V2_PIN_NAV_SW))
#define ADJUST_INPUTS (PIN_BIT(V2_PIN_ADJUST_A) | PIN_BIT(V2_PIN_ADJUST_B) | PIN_BIT(V2_PIN_ADJUST_SW))
static uint32_t previous_levels;
static uint32_t debouncing_buttons;
static const char *const menu[MENU_COUNT] = {"STATUS", "ALARMS", "LOCAL MANUAL", "BOARD AUTO", "STOP", "CLEAR OCP", "START"};
static unsigned selected;
static bool adjust_fan;
static bool confirming;
static uint32_t confirmation_ms;
static const char *result_text = "";
#endif

static unsigned screen_state;
static unsigned command_index;
static unsigned scanline;
static bool backlight_on;
static uint32_t phase_ms;
static char text[ROWS][COLUMNS + 1];
/* A row queued for transmission is immutable until its last raster is sent.
 * Newer snapshots stay in text and are compared against that queued row. */
static char displayed[ROWS][COLUMNS + 1];
static bool compose_requested;
static unsigned pending_rows;
static unsigned next_row;
static struct {
    unsigned row;
    unsigned first_cell;
    unsigned cells;
    unsigned raster;
} span;

static void init_output(unsigned pin, bool value)
{
    gpio_init(pin);
    gpio_put(pin, value);
    gpio_set_dir(pin, GPIO_OUT);
}

#if HWCC_V2_ENABLE_EC11
static uint8_t encoder_ab(const encoder_t *encoder, uint32_t levels)
{
    return (uint8_t)((((levels >> encoder->pin_a) & 1u) << 1) | ((levels >> encoder->pin_b) & 1u));
}

static void encoder_init_pins(const encoder_t *encoder)
{
    const unsigned inputs[] = {encoder->pin_a, encoder->pin_b, encoder->pin_button};
    for (unsigned i = 0; i < 3; ++i) {
        gpio_init(inputs[i]);
        gpio_pull_up(inputs[i]);
    }
}

static void encoder_reset(encoder_t *encoder, uint32_t levels, uint32_t now_ms)
{
    encoder->ab = encoder_ab(encoder, levels);
    encoder->transition_count = 0;
    encoder->last_sample = encoder->stable = !(levels & PIN_BIT(encoder->pin_button));
    encoder->changed_ms = now_ms;
}

static encoder_event_t encoder_poll(encoder_t *encoder, uint32_t levels, uint32_t now_ms)
{
    static const int8_t direction[16] = {0, 1, -1, 0, -1, 0, 0, 1, 1, 0, 0, -1, 0, -1, 1, 0};
    encoder_event_t event = {0};
    const uint8_t ab = encoder_ab(encoder, levels);
    if (encoder->ab != ab) {
        if ((encoder->ab ^ ab) == 3u) {
            encoder->transition_count = 0;
        } else {
            encoder->transition_count += direction[(encoder->ab << 2) | ab];
            if (encoder->transition_count >= V2_ENCODER_EDGES_PER_DETENT ||
                encoder->transition_count <= -V2_ENCODER_EDGES_PER_DETENT) {
                event.delta = encoder->transition_count > 0 ? 1 : -1;
                encoder->transition_count = 0;
            }
        }
        encoder->ab = ab;
    }

    const uint32_t button = PIN_BIT(encoder->pin_button);
    const bool pressed = !(levels & button);
    if (pressed != encoder->last_sample) {
        encoder->last_sample = pressed;
        encoder->changed_ms = now_ms;
        if (pressed != encoder->stable) debouncing_buttons |= button;
        else debouncing_buttons &= ~button;
    } else if (pressed != encoder->stable && now_ms - encoder->changed_ms >= 25u) {
        encoder->stable = pressed;
        debouncing_buttons &= ~button;
        event.pressed = pressed;
    }
    return event;
}
#endif

static void lcd_send(bool data, const uint8_t *bytes, size_t length)
{
    gpio_put(V2_PIN_LCD_DC, data);
    gpio_put(V2_PIN_LCD_CS, false);
    spi_write_blocking(spi0, bytes, length);
    gpio_put(V2_PIN_LCD_CS, true);
}

static void lcd_command(uint8_t command, const uint8_t *bytes, unsigned count)
{
    lcd_send(false, &command, 1);
    for (unsigned i = 0; i < count; ++i) {
        lcd_send(true, bytes + i, 1);
    }
}

#if V2_LCD_DMA
enum { DMA_ROWS = 4 };
static int lcd_dma = -1;
static bool pixels_in_flight;

static void init_pixel_dma(void)
{
    if (lcd_dma < 0) lcd_dma = dma_claim_unused_channel(false);
    if (lcd_dma < 0) return;
    dma_channel_config config = dma_channel_get_default_config(lcd_dma);
    channel_config_set_transfer_data_size(&config, DMA_SIZE_8);
    channel_config_set_dreq(&config, spi_get_dreq(spi0, true));
    channel_config_set_read_increment(&config, true);
    channel_config_set_write_increment(&config, false);
    dma_channel_configure(lcd_dma, &config, &spi_get_hw(spi0)->dr, NULL, 0, false);
}

static bool pixels_finished(void)
{
    if (!pixels_in_flight) return true;
    if (dma_channel_is_busy(lcd_dma) || spi_is_busy(spi0)) return false;
    /* Write-only PL022 keeps shifting with RX full. Discard RX and clear the
     * sticky overrun before the next command, as spi_write_blocking does. */
    while (spi_is_readable(spi0)) (void)spi_get_hw(spi0)->dr;
    spi_get_hw(spi0)->icr = SPI_SSPICR_RORIC_BITS;
    gpio_put(V2_PIN_LCD_CS, true);
    pixels_in_flight = false;
    return true;
}
#endif

static void send_pixels(const uint8_t *pixels, unsigned length)
{
#if V2_LCD_DMA
    if (lcd_dma >= 0) {
        gpio_put(V2_PIN_LCD_DC, true);
        gpio_put(V2_PIN_LCD_CS, false);
        pixels_in_flight = true;
        dma_channel_transfer_from_buffer_now(lcd_dma, pixels, length);
        return;
    }
#endif
    lcd_send(true, pixels, length);
}

void panel_v2_init(uint32_t now_ms)
{
#if V2_LCD_DMA
    if (pixels_in_flight) {
        dma_channel_abort(lcd_dma);
        while (!pixels_finished()) tight_loop_contents();
    }
#endif
#if HWCC_V2_ENABLE_EC11
    encoder_init_pins(&nav);
    encoder_init_pins(&adjust);
    previous_levels = gpio_get_all();
    debouncing_buttons = 0;
    encoder_reset(&nav, previous_levels, now_ms);
    encoder_reset(&adjust, previous_levels, now_ms);
#endif
    init_output(V2_PIN_LCD_CS, true);
    init_output(V2_PIN_LCD_DC, false);
    init_output(V2_PIN_LCD_RESET, true);
    init_output(V2_PIN_LCD_BL, !V2_LCD_BL_ACTIVE);
    spi_init(spi0, V2_LCD_SPI_HZ);
    spi_set_format(spi0, 8, SPI_CPOL_0, SPI_CPHA_0, SPI_MSB_FIRST);
    gpio_set_function(V2_PIN_LCD_SCK, GPIO_FUNC_SPI);
    gpio_set_function(V2_PIN_LCD_MOSI, GPIO_FUNC_SPI);
#if V2_LCD_DMA
    init_pixel_dma();
#endif
#if HWCC_V2_ENABLE_EC11
    selected = VIEW_STATUS;
    adjust_fan = false;
    confirming = false;
    confirmation_ms = now_ms;
    result_text = "";
#endif
    screen_state = RESET_HIGH;
    command_index = 0;
    scanline = 0;
    backlight_on = false;
    pending_rows = 0;
    next_row = 0;
    span.cells = 0;
    compose_requested = true;
    phase_ms = now_ms;
}

#if HWCC_V2_ENABLE_EC11
static uint8_t adjusted_duty(uint8_t duty, int delta)
{
    const int candidate = (int)duty + delta * 5;
    return candidate < 0 ? 0 : candidate > 100 ? 100 : (uint8_t)candidate;
}

static const char *result_label(v2_result_t result)
{
    switch (result) {
    case V2_OK: return "DONE";
    case V2_STATE_BLOCKED: return "BLOCKED BY BOARD STATE";
    case V2_SAVE_FAILED: return "STORAGE ERROR";
    default: return "OPERATION REJECTED";
    }
}

static void confirm_action(controller_v2_t *controller, uint32_t now_ms)
{
    v2_result_t result;
    switch (selected) {
    case LOCAL_MANUAL: result = controller_v2_local_mode(controller, true); break;
    case BOARD_AUTO: result = controller_v2_local_mode(controller, false); break;
    case STOP: result = controller_v2_stop(controller); break;
    case CLEAR_OCP:
    case START:
        if (!confirming) {
            confirming = true;
            confirmation_ms = now_ms;
            result_text = "PRESS NAV AGAIN TO CONFIRM";
            return;
        }
        confirming = false;
        result = selected == START ? controller_v2_start(controller, false) : controller_v2_clear_ocp(controller);
        break;
    default: return;
    }
    result_text = controller->stopping && selected == STOP ? "" : result_label(result);
}

void panel_v2_poll_input(controller_v2_t *controller, uint32_t now_ms)
{
    const uint32_t levels = gpio_get_all();
    const uint32_t active_inputs = (levels ^ previous_levels) | debouncing_buttons;
    previous_levels = levels;
    encoder_event_t nav_event = {0}, adjust_event = {0};
    if (active_inputs & NAV_INPUTS) nav_event = encoder_poll(&nav, levels, now_ms);
    if (active_inputs & ADJUST_INPUTS) adjust_event = encoder_poll(&adjust, levels, now_ms);
    if (confirming && now_ms - confirmation_ms >= 3000u) {
        confirming = false;
        result_text = "CONFIRMATION EXPIRED";
        compose_requested = true;
    }
    if (nav_event.delta) {
        selected = (unsigned)((int)selected + nav_event.delta + MENU_COUNT) % MENU_COUNT;
        confirming = false;
        result_text = "";
        compose_requested = true;
    } else if (nav_event.pressed) {
        confirm_action(controller, now_ms);
        compose_requested = true;
    }
    if (adjust_event.pressed) {
        adjust_fan = !adjust_fan;
        compose_requested = true;
    }
    if (adjust_event.delta && controller->status.mode == V2_LOCAL_MANUAL) {
        const uint8_t duty = controller->local_target.duty[adjust_fan ? 2 : 0];
        result_text = result_label(controller_v2_local_duty(controller, adjust_fan,
            adjusted_duty(duty, adjust_event.delta)));
        compose_requested = true;
    }
}
#endif

static const uint8_t font[36][5] = {
    {0x3E,0x51,0x49,0x45,0x3E}, {0x00,0x42,0x7F,0x40,0x00}, {0x42,0x61,0x51,0x49,0x46},
    {0x21,0x41,0x45,0x4B,0x31}, {0x18,0x14,0x12,0x7F,0x10}, {0x27,0x45,0x45,0x45,0x39},
    {0x3C,0x4A,0x49,0x49,0x30}, {0x01,0x71,0x09,0x05,0x03}, {0x36,0x49,0x49,0x49,0x36},
    {0x06,0x49,0x49,0x29,0x1E}, {0x7E,0x11,0x11,0x11,0x7E}, {0x7F,0x49,0x49,0x49,0x36},
    {0x3E,0x41,0x41,0x41,0x22}, {0x7F,0x41,0x41,0x22,0x1C}, {0x7F,0x49,0x49,0x49,0x41},
    {0x7F,0x09,0x09,0x09,0x01}, {0x3E,0x41,0x49,0x49,0x7A}, {0x7F,0x08,0x08,0x08,0x7F},
    {0x00,0x41,0x7F,0x41,0x00}, {0x20,0x40,0x41,0x3F,0x01}, {0x7F,0x08,0x14,0x22,0x41},
    {0x7F,0x40,0x40,0x40,0x40}, {0x7F,0x02,0x0C,0x02,0x7F}, {0x7F,0x04,0x08,0x10,0x7F},
    {0x3E,0x41,0x41,0x41,0x3E}, {0x7F,0x09,0x09,0x09,0x06}, {0x3E,0x41,0x51,0x21,0x5E},
    {0x7F,0x09,0x19,0x29,0x46}, {0x46,0x49,0x49,0x49,0x31}, {0x01,0x01,0x7F,0x01,0x01},
    {0x3F,0x40,0x40,0x40,0x3F}, {0x0F,0x30,0x40,0x30,0x0F}, {0x3F,0x40,0x38,0x40,0x3F},
    {0x63,0x14,0x08,0x14,0x63}, {0x07,0x08,0x70,0x08,0x07}, {0x61,0x51,0x49,0x45,0x43},
};

static uint8_t glyph_column(char ch, unsigned column)
{
    if (ch >= '0' && ch <= '9') return font[ch - '0'][column];
    if (ch >= 'A' && ch <= 'Z') return font[ch - 'A' + 10][column];
    if (ch == '-') return 0x08;
    if (ch == '.') return column == 2u ? 0x60 : 0;
    if (ch == ':') return column == 2u ? 0x24 : 0;
    if (ch == '/') return (uint8_t)(0x20u >> column);
    if (ch == '%') return (uint8_t)((0x20u >> column) | (column == 0 ? 0x03u : column == 4 ? 0x60u : 0));
    return 0;
}

static void lcd_window(unsigned x, unsigned y, unsigned width, unsigned height)
{
    const unsigned right = x + width - 1;
    y += Y_OFFSET;
    const unsigned bottom = y + height - 1;
    const uint8_t columns[] = {(uint8_t)(x >> 8), (uint8_t)x, (uint8_t)(right >> 8), (uint8_t)right};
    const uint8_t rows[] = {(uint8_t)(y >> 8), (uint8_t)y, (uint8_t)(bottom >> 8), (uint8_t)bottom};
    lcd_command(0x2A, columns, sizeof(columns));
    lcd_command(0x2B, rows, sizeof(rows));
    lcd_command(0x2C, NULL, 0);
}

/* Each glyph is doubled horizontally and vertically. The caller clears the
 * entire transfer first so shortening text also repaints the old background. */
static void render_glyph_line(uint8_t *pixels, unsigned row, const char *chars, unsigned cells, unsigned raster)
{
    const uint16_t color = row == 0 ? 0x5E7Fu : row == ROWS - 1 ? 0xFFD2u : 0xFFFFu;
    const uint8_t mask = (uint8_t)(1u << (raster / 2));
    for (unsigned cell = 0; cell < cells && chars[cell]; ++cell) {
        for (unsigned column = 0; column < 5; ++column) {
            if (glyph_column(chars[cell], column) & mask) {
                const unsigned offset = (cell * CELL_WIDTH + column * 2) * 2;
                pixels[offset] = pixels[offset + 2] = (uint8_t)(color >> 8);
                pixels[offset + 1] = pixels[offset + 3] = (uint8_t)color;
            }
        }
    }
}

static const char *temp_label(const v2_temp_t *temperature, char output[12])
{
    if (temperature->quality != V2_VALID) return "--";
    const int value = temperature->value;
    const unsigned magnitude = (unsigned)(value < 0 ? -value : value);
    snprintf(output, 12, "%s%u.%02u", value < 0 ? "-" : "", magnitude / 100u, magnitude % 100u);
    return output;
}

#if HWCC_V2_ENABLE_EC11
static void append_alarm(unsigned row, bool active, const char *label)
{
    if (active) {
        const size_t used = strlen(text[row]);
        snprintf(text[row] + used, sizeof(text[row]) - used, "%s%s", used ? "  " : "", label);
    }
}

static void compose_alarms(const v2_status_t *status)
{
    for (unsigned row = 1; row <= 4; ++row) {
        text[row][0] = '\0';
    }
    /* Abbreviate only when three alarms share a 35-column row. */
    const bool current_lost = status->flags & V2_FLAG_CURRENT_LOST;
    const bool fan_stall = status->flags & V2_FLAG_FAN_STALL;
    append_alarm(1, status->flags & V2_FLAG_OCP, current_lost && fan_stall ? "OCP" : "OVERCURRENT");
    append_alarm(1, current_lost, "CURRENT LOST");
    append_alarm(1, fan_stall, "FAN STALL");

    append_alarm(2, status->flags & V2_FLAG_NO_FLOW, "NO FLOW");
    append_alarm(2, status->flags & V2_FLAG_WATER_INCOMPLETE, "WATER TEMP ERR");
    append_alarm(2, status->ambient_active == V2_AMBIENT_NONE, "NO AMBIENT");

    const bool force_cooling = status->flags & V2_FLAG_FORCE_COOLING;
    const bool fan_tach_lost = status->flags & V2_FLAG_FAN_TACH_LOST;
    append_alarm(3, force_cooling, "FORCE COOL");
    append_alarm(3, status->flags & V2_FLAG_STORAGE_ERROR, force_cooling && fan_tach_lost ? "NVM ERR" : "STORAGE ERROR");
    append_alarm(3, fan_tach_lost, "FAN TACH LOST");

    append_alarm(4, status->pump_loop == V2_LOOP_FALLBACK, "PUMP FALLBACK");
    append_alarm(4, status->fan_loop == V2_LOOP_FALLBACK, "FAN FALLBACK");
    if (text[1][0] == '\0' && text[2][0] == '\0' && text[3][0] == '\0' && text[4][0] == '\0') {
        append_alarm(1, true, "NO ACTIVE ALARMS");
    }
}
#endif

static void compose_status(const v2_status_t *status, const v2_inputs_t *inputs)
{
    static const char *const sources[] = {"--", "AHT21", "DS18B20"};
    snprintf(text[1], sizeof(text[1]), "%u/%u/%u%%  SWITCH %u", status->applied.duty[0], status->applied.duty[1],
             status->applied.duty[2], status->applied.switches);
    char flow[11] = "--", current[12] = "--";
    const bool estimated_flow = inputs->flow.quality == V2_DISPLAY_ESTIMATE;
    if (inputs->flow.quality == V2_VALID || estimated_flow) {
        snprintf(flow, sizeof(flow), "%lu", (unsigned long)inputs->flow.ml_min);
    }
    if (inputs->current.quality == V2_VALID) {
        snprintf(current, sizeof(current), "%ld", (long)inputs->current.ma);
    }
    char a[12], b[12], c[12];
    snprintf(text[2], sizeof(text[2]), "%s%s ML/MIN %sMA", estimated_flow ? "EST " : "", flow, current);
    snprintf(text[3], sizeof(text[3]), "WATER %s/%s C  PLATE %s", temp_label(&status->temperature[0], a),
             temp_label(&status->temperature[1], b), temp_label(&status->temperature[3], c));
    snprintf(text[4], sizeof(text[4]), "AMBIENT %s C  %s", status->ambient_active == V2_AMBIENT_NONE ? "--" :
             temp_label(&status->temperature[status->ambient_active == V2_AMBIENT_AHT21 ? 4 : 2], a),
             sources[status->ambient_active]);
}

static void compose(const controller_v2_t *controller)
{
    static const char *const modes[] = {"BOARD AUTO", "LOCAL", "HOST MANUAL", "HOST AUTO"};
    static const char *const states[] = {"CHECK", "RUN", "STOPPED", "OCP", "WAIT START", "RESERVED"};
    const v2_status_t *status = &controller->status;
    /* Treat the unused cells after a shorter string as empty glyphs. */
    memset(text, 0, sizeof(text));
    snprintf(text[0], sizeof(text[0]), "%s  %s", modes[status->mode],
             controller->stopping ? "STOPPING" : states[status->output_state]);
#if HWCC_V2_ENABLE_EC11
    if (selected == VIEW_ALARMS) {
        compose_alarms(status);
    } else {
        compose_status(status, &controller->inputs);
    }
    snprintf(text[5], sizeof(text[5]), "MENU %s  ADJUST %s", menu[selected], adjust_fan ? "FAN" : "PUMPS");
    const char *message = result_text;
#else
    compose_status(status, &controller->inputs);
    const char *message = "";
#endif
    if (message[0] == '\0' && !controller->output_enabled) {
        message = "OUTPUT PROFILE UNCONFIRMED";
    }
    const v2_power_t *power = &controller->power;
    if (controller->stopping) message = "RAMPING DOWN";
    if (!message[0] && power->state == POWER_STANDBY) message = "PC STANDBY";
    if (!message[0] && power->state == POWER_PREPARED) message = "WAIT USB POWER OFF";
    if (!message[0] && power->stage > CHECK_IDLE && power->stage < CHECK_COMPLETE) {
        static const char *const checks[] = {"", "TEST PUMP A", "TEST PUMP B", "TEST FAN", "CHECK FLOW"};
        message = checks[power->stage];
    }
    if (!message[0] && (power->stalled || power->invalid)) {
        snprintf(text[6], sizeof(text[6]), "STALL %u  TACH LOST %u",
                 power->stalled, power->invalid);
    } else {
        snprintf(text[6], sizeof(text[6]), "%s", message);
    }
}

static void paint_first_chunk(uint8_t *pixels, unsigned capacity)
{
    if (scanline == 0) {
        memcpy(displayed, text, sizeof(displayed));
        lcd_window(0, 0, WIDTH, HEIGHT);
    }
    unsigned lines = capacity / (WIDTH * 2);
    if (lines > HEIGHT - scanline) lines = HEIGHT - scanline;
    const unsigned bytes = lines * WIDTH * 2;
    memset(pixels, 0, bytes);
    for (unsigned i = 0; i < lines; ++i) {
        const unsigned row = (scanline + i) / ROW_HEIGHT;
        const unsigned raster = (scanline + i) % ROW_HEIGHT;
        if (row < ROWS && raster >= GLYPH_TOP && raster < GLYPH_TOP + GLYPH_HEIGHT) {
            render_glyph_line(pixels + (i * WIDTH + LEFT_MARGIN) * 2, row, displayed[row],
                              COLUMNS, raster - GLYPH_TOP);
        }
    }
    send_pixels(pixels, bytes);
    scanline += lines;
}

static void start_span(void)
{
    /* Resume after the preceding row, even if it changed again during its transfer. */
    while (!(pending_rows & (1u << next_row))) next_row = (next_row + 1) % ROWS;
    const unsigned row = next_row;
    next_row = (row + 1) % ROWS;
    pending_rows &= ~(1u << row);

    unsigned first = 0, end = COLUMNS;
    while (displayed[row][first] == text[row][first]) ++first;
    while (displayed[row][end - 1] == text[row][end - 1]) --end;
    memcpy(displayed[row], text[row], sizeof(displayed[row]));
    span.row = row;
    span.first_cell = first;
    span.cells = end - first;
    span.raster = 0;
    /* SPI0 belongs to the v2 LCD. Its GRAM cursor continues on subsequent
     * data transfers, so the other background slots can run between chunks. */
    lcd_window(LEFT_MARGIN + first * CELL_WIDTH, row * ROW_HEIGHT + GLYPH_TOP,
               span.cells * CELL_WIDTH, GLYPH_HEIGHT);
}

static void paint_span(uint8_t *pixels, unsigned capacity)
{
    const unsigned width = span.cells * CELL_WIDTH;
    unsigned lines = capacity / (width * 2);
    if (lines > GLYPH_HEIGHT - span.raster) lines = GLYPH_HEIGHT - span.raster;
    const unsigned bytes = lines * width * 2;
    memset(pixels, 0, bytes);
    for (unsigned i = 0; i < lines; ++i) {
        render_glyph_line(pixels + i * width * 2, span.row,
                          displayed[span.row] + span.first_cell, span.cells, span.raster + i);
    }
    send_pixels(pixels, bytes);
    span.raster += lines;
    if (span.raster == GLYPH_HEIGHT) span.cells = 0;
}

static void refresh_display(const controller_v2_t *controller, uint32_t now_ms)
{
#if V2_LCD_DMA
    /* DMA owns the buffer and CS until the final bit has left SPI0. */
    static uint8_t pixels[DMA_ROWS * WIDTH * 2];
    if (!pixels_finished()) return;
    const unsigned capacity = lcd_dma >= 0 ? sizeof(pixels) : WIDTH * 2;
#else
    uint8_t pixels[WIDTH * 2];
    const unsigned capacity = sizeof(pixels);
#endif
    if (scanline == HEIGHT && !backlight_on) {
        gpio_put(V2_PIN_LCD_BL, V2_LCD_BL_ACTIVE);
        backlight_on = true;
    }
    if (compose_requested || now_ms - phase_ms >= REFRESH_MS) {
        compose_requested = false;
        phase_ms = now_ms;
        compose(controller);
        pending_rows = 0;
        if (scanline != 0) {
            for (unsigned row = 0; row < ROWS; ++row) {
                if (memcmp(displayed[row], text[row], COLUMNS) != 0) pending_rows |= 1u << row;
            }
        }
    }
    if (scanline < HEIGHT) {
        paint_first_chunk(pixels, capacity);
    } else if (span.cells || pending_rows) {
        if (!span.cells) start_span();
        paint_span(pixels, capacity);
    }
}

void panel_v2_poll_display(const controller_v2_t *controller, uint32_t now_ms)
{
    const uint32_t elapsed = now_ms - phase_ms;
    switch (screen_state) {
    case RESET_HIGH:
        if (elapsed >= 10u) { gpio_put(V2_PIN_LCD_RESET, false); screen_state = RESET_LOW; phase_ms = now_ms; }
        break;
    case RESET_LOW:
        if (elapsed >= 120u) { gpio_put(V2_PIN_LCD_RESET, true); screen_state = RESET_RECOVERY; phase_ms = now_ms; }
        break;
    case RESET_RECOVERY:
        if (elapsed >= 120u) screen_state = REGISTERS;
        break;
    case REGISTERS:
        if (command_index < sizeof(init_commands) / sizeof(init_commands[0])) {
            const lcd_command_t *step = &init_commands[command_index++];
            lcd_command(step->command, step->values, step->count);
        } else {
            lcd_command(0x11, NULL, 0);
            screen_state = WAKE;
            phase_ms = now_ms;
        }
        break;
    case WAKE:
        if (elapsed >= 120u) { lcd_command(0x29, NULL, 0); screen_state = SHOW; phase_ms = now_ms; }
        break;
    case SHOW:
        if (elapsed >= 20u) {
            const uint8_t madctl = 0xA0;
            lcd_command(0x36, &madctl, 1);
            lcd_command(0x20, NULL, 0);
            screen_state = DRAW;
        }
        break;
    case DRAW:
        refresh_display(controller, now_ms);
        break;
    }
}
#endif
