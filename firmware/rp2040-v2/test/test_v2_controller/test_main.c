#include "controller_v2.h"
#include "../../src/control/controller_v2_internal.h"
#include "tach_rpm.h"

#include <stdio.h>
#include <string.h>
#include <unity.h>

#define DEVICE_ID UINT64_C(0xA57E7D0504030201)
#define HELLO_NONCE UINT64_C(0x1122334455667788)
#define SESSION_ID UINT64_C(0x0123456789ABCDEF)

typedef struct {
    controller_v2_t board;
    v2_inputs_t input;
    v2_output_t physical;
    v2_record_t flash;
    usb_cdc_frame_t tx;
    uint8_t tx_data[USB_CDC_MAX_PAYLOAD_SIZE];
    uint64_t nonce;
    uint32_t request_seq;
    unsigned tx_count;
    unsigned save_count;
    bool flash_failed;
    bool tx_busy;
    bool simulate_startup;
} fixture_t;

static const v2_record_t READY = {.config = {
    .revision = 4,
    .flow_target_ml_min = 1500,
    .flow_k_ppl = 450,
    .ambient_preferred = V2_AMBIENT_AHT21,
}};

void setUp(void) {}
void tearDown(void) {}

static void apply(void *context, const v2_output_t *output)
{
    fixture_t *f = context;
    f->physical = *output;
}

static bool commit(void *context, const v2_record_t *record)
{
    fixture_t *f = context;
    TEST_ASSERT_EQUAL_UINT(0, f->physical.switches);
    TEST_ASSERT_EACH_EQUAL_UINT8(0, f->physical.duty, 3);
    TEST_ASSERT_TRUE(v2_record_valid(record));
    ++f->save_count;
    if (!f->flash_failed) {
        f->flash = *record;
    }
    return !f->flash_failed;
}

static uint64_t nonce(void *context)
{
    fixture_t *f = context;
    return ++f->nonce;
}

static bool send(void *context, const usb_cdc_frame_t *frame)
{
    fixture_t *f = context;
    if (f->tx_busy) {
        return false;
    }
    ++f->tx_count;
    f->tx = *frame;
    memcpy(f->tx_data, frame->payload, frame->payload_len);
    f->tx.payload = f->tx_data;
    return true;
}

static void init(fixture_t *f, bool output_enabled, const v2_record_t *record)
{
    memset(f, 0, sizeof(*f));
    f->nonce = HELLO_NONCE - 1;
    const v2_ops_t ops = {
        .context = f,
        .apply = apply,
        .commit = commit,
        .nonce = nonce,
        .send = send,
    };
    controller_v2_init(&f->board, &ops, DEVICE_ID, output_enabled, record, false);
}

static void sample_step(fixture_t *f, uint32_t ms)
{
    /* Existing steady-state tests begin after successful channel checks.
     * Power tests below drive real timestamped tachometer windows. */
    if (!f->simulate_startup && f->board.waiting_first_sample) {
        f->board.waiting_first_sample = false;
        f->board.power.stage = CHECK_COMPLETE;
        f->board.power.passed = 7;
    }
    f->input.current.age_ms = 0;
    ++f->input.current.seq;
    controller_v2_step(&f->board, ms, &f->input);
}

static void healthy(fixture_t *f, uint32_t ms)
{
    f->input.current.quality = V2_VALID;
    f->input.current.ma = 270;
    f->input.current.raw_ma = 350;
    sample_step(f, ms);
}

static void finish_stop(fixture_t *f)
{
    for (unsigned i = 0; i < 20 && f->board.stopping; ++i) {
        healthy(f, f->board.now_ms + 100);
    }
    TEST_ASSERT_FALSE(f->board.stopping);
    TEST_ASSERT_EQUAL_UINT(0, f->physical.switches);
}

static uint32_t u32_le(const uint8_t *p)
{
    return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static void append_u32(uint8_t *p, uint32_t value)
{
    for (unsigned i = 0; i < 4; ++i) {
        p[i] = (uint8_t)(value >> (8 * i));
    }
}

static void receive(fixture_t *f, uint64_t session, uint32_t seq, uint8_t kind,
                    const uint8_t *payload, uint16_t len)
{
    const usb_cdc_frame_t frame = {
        .major = USB_CDC_MAJOR_VERSION,
        .minor = USB_CDC_MINOR_VERSION,
        .kind = kind,
        .session_id = session,
        .seq = seq,
        .payload_len = len,
        .payload = payload,
    };
    controller_v2_rx(&f->board, &frame);
}

static void request(fixture_t *f, uint8_t kind, const uint8_t *payload, uint16_t len)
{
    receive(f, SESSION_ID, ++f->request_seq, kind, payload, len);
}

static void ack(const fixture_t *f, v2_result_t result)
{
    TEST_ASSERT_EQUAL_UINT(V2_ACK, f->tx.kind);
    TEST_ASSERT_EQUAL_UINT(13, f->tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(f->request_seq, u32_le(f->tx_data));
    TEST_ASSERT_EQUAL_UINT(result, f->tx_data[4]);
}

static void open_session(fixture_t *f, uint32_t time)
{
    controller_v2_link(&f->board, true);
    healthy(f, time);
    TEST_ASSERT_EQUAL_UINT(V2_HELLO, f->tx.kind);
    TEST_ASSERT_EQUAL_UINT(18, f->tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(0, f->tx.seq);
    TEST_ASSERT_EQUAL_HEX64(0, f->tx.session_id);
    TEST_ASSERT_EQUAL_UINT(V2_CONTROL_PROFILE, f->tx_data[16]);
    uint8_t hello_nonce[8];
    memcpy(hello_nonce, f->tx_data + 8, sizeof(hello_nonce));
    request(f, V2_OPEN_SESSION, hello_nonce, sizeof(hello_nonce));
    ack(f, V2_OK);
    TEST_ASSERT_EQUAL_UINT(1, f->tx.seq);
    TEST_ASSERT_FALSE(f->board.write_allowed);
}

static void enable_writes(fixture_t *f)
{
    const uint8_t enable = 1;
    request(f, V2_SET_WRITE_PERMISSION, &enable, 1);
    ack(f, V2_OK);
}

static uint32_t acquire(fixture_t *f, uint8_t mode)
{
    request(f, V2_ACQUIRE_CONTROL, &mode, 1);
    ack(f, V2_OK);
    const uint32_t grant = u32_le(f->tx_data + 5);
    TEST_ASSERT_NOT_EQUAL(0, grant);
    return grant;
}

static void targets(uint8_t target[16], uint32_t grant, uint32_t ref)
{
    append_u32(target, grant);
    append_u32(target + 4, READY.config.revision);
    append_u32(target + 8, ref);
    target[12] = 80;
    target[13] = 80;
    target[14] = 25;
    target[15] = 7;
}

static void test_open_read_only_and_reconnect(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 10);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_CHECKING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_RUNNING, f.flash.flags);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    open_session(&f, 30);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);

    healthy(&f, 55);
    TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(108, f.tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(V2_BOARD_AUTO, f.tx_data[4]);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f.tx_data[5]);
    TEST_ASSERT_EQUAL_UINT(4, u32_le(f.tx_data + 12));
    TEST_ASSERT_EQUAL_UINT(35, f.tx_data[16]);
    TEST_ASSERT_EQUAL_UINT(270, u32_le(f.tx_data + 27));
    TEST_ASSERT_EQUAL_UINT(V2_WAITING, f.tx_data[40]);
    TEST_ASSERT_EQUAL_HEX32(UINT32_MAX, u32_le(f.tx_data + 41));

    request(&f, V2_STOP, NULL, 0);
    ack(&f, V2_NO_PERMISSION);
    TEST_ASSERT_EQUAL_UINT(1, f.save_count);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);

    request(&f, V2_GET_CONFIG, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(V2_CONFIG, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(59, f.tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(f.request_seq, u32_le(f.tx_data));
    v2_config_t decoded;
    v2_config_decode(&decoded, f.tx_data + 4);
    TEST_ASSERT_EQUAL_UINT(1500, decoded.flow_target_ml_min);
    TEST_ASSERT_EQUAL_UINT(450, decoded.flow_k_ppl);

    f.input.probe_count = 16;
    memset(f.input.probes, 4, sizeof(f.input.probes));
    healthy(&f, 75);
    request(&f, V2_LIST_PROBES, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(V2_PROBES, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(133, f.tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(16, f.tx_data[4]);
    TEST_ASSERT_EACH_EQUAL_UINT8(4, f.tx_data + 5, 128);

    f.input.probe_centi_c[0] = -1;
    f.input.probe_centi_c[15] = INT16_MIN;
    healthy(&f, 80);
    request(&f, V2_GET_PROBE_TEMPERATURES, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(V2_PROBE_TEMPERATURES, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(165, f.tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(16, f.tx_data[4]);
    TEST_ASSERT_EACH_EQUAL_UINT8(0xff, f.tx_data + 13, 2);
    TEST_ASSERT_EQUAL_UINT8(0, f.tx_data[163]);
    TEST_ASSERT_EQUAL_UINT8(0x80, f.tx_data[164]);

    enable_writes(&f);
    (void)acquire(&f, V2_HOST_MANUAL);
    controller_v2_link(&f.board, false);
    TEST_ASSERT_EQUAL_UINT(0, f.board.grant_id);
    TEST_ASSERT_EQUAL_UINT(V2_BOARD_AUTO, f.board.status.mode);
    controller_v2_link(&f.board, true);
    const uint8_t old_nonce[] = {0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11};
    const unsigned sends = f.tx_count;
    receive(&f, SESSION_ID, 1, V2_OPEN_SESSION, old_nonce, sizeof(old_nonce));
    receive(&f, SESSION_ID, 30, V2_STOP, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(sends, f.tx_count);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    healthy(&f, 95);
    TEST_ASSERT_EQUAL_UINT(V2_HELLO, f.tx.kind);
    TEST_ASSERT_NOT_EQUAL(0, memcmp(old_nonce, f.tx_data + 8, 8));
}

static void test_protection_requests_replay_once_and_never_reuse_lease(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 5);
    open_session(&f, 20);
    enable_writes(&f);
    const uint32_t grant = acquire(&f, V2_HOST_MANUAL);
    uint8_t target[16];
    targets(target, grant, 0);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT(80, f.physical.duty[0]);
    const uint32_t target_seq = f.request_seq;
    const uint32_t baseline_tx_seq = f.tx.seq;

    healthy(&f, 800);
    healthy(&f, 1500);
    receive(&f, SESSION_ID, target_seq, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_OK);
    TEST_ASSERT_TRUE(f.tx.seq > baseline_tx_seq);
    target[12] = 99;
    const unsigned sends = f.tx_count;
    receive(&f, SESSION_ID, target_seq, V2_SET_TARGETS, target, sizeof(target));
    receive(&f, SESSION_ID + 1, target_seq + 5, V2_STOP, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(sends, f.tx_count);
    TEST_ASSERT_EQUAL_UINT(80, f.physical.duty[0]);

    request(&f, V2_GET_CONFIG, NULL, 0);
    healthy(&f, 2020);
    TEST_ASSERT_EQUAL_UINT(0, f.board.grant_id);
    TEST_ASSERT_EQUAL_UINT(V2_BOARD_AUTO, f.board.status.mode);
    const uint32_t fresh_grant = acquire(&f, V2_HOST_MANUAL);
    TEST_ASSERT_NOT_EQUAL(grant, fresh_grant);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_WRONG_GRANT);

    f.tx_busy = true;
    const unsigned saves = f.save_count;
    request(&f, V2_GET_CONFIG, NULL, 0);
    TEST_ASSERT_TRUE(f.board.reply_pending);
    TEST_ASSERT_EQUAL_UINT(V2_CONFIG, f.board.reply_kind);
    const uint8_t invalid_stop = 0;
    request(&f, V2_STOP, &invalid_stop, 1);
    TEST_ASSERT_EQUAL_UINT(saves, f.save_count);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);

    request(&f, V2_STOP, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(saves, f.save_count);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(0, f.board.grant_id);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, v2_acquire(&f.board, V2_HOST_MANUAL));
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_local_mode(&f.board, true));
    f.tx_busy = false;
    const unsigned before_retry = f.tx_count;
    receive(&f, SESSION_ID, f.request_seq, V2_STOP, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(before_retry, f.tx_count);
    f.tx_busy = true;
    finish_stop(&f);
    TEST_ASSERT_EQUAL_UINT(saves + 1, f.save_count);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_TRUE(f.board.reply_pending);
    f.tx_busy = false;
    receive(&f, SESSION_ID, f.request_seq, V2_STOP, NULL, 0);
    ack(&f, V2_OK);
    receive(&f, SESSION_ID, f.request_seq, V2_STOP, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(saves + 1, f.save_count);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, f.flash.flags);
}

static void test_host_auto_uses_fresh_transmitted_references_and_panel_can_take_over(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 5);
    f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = 1, .ml_min = 1500};
    open_session(&f, 20);
    enable_writes(&f);
    const uint32_t grant = acquire(&f, V2_HOST_AUTO);
    healthy(&f, 40);
    TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
    const uint32_t untransmitted = f.tx.seq;
    uint8_t target[16];
    targets(target, grant, untransmitted);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_STALE_DATA);

    healthy(&f, 600);
    controller_v2_telemetry_sent(&f.board, SESSION_ID, untransmitted);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_STALE_DATA);

    healthy(&f, 630);
    TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
    targets(target, grant, f.tx.seq);
    controller_v2_telemetry_sent(&f.board, SESSION_ID, f.tx.seq);
    --target[13];
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_BAD_PAYLOAD);
    ++target[13];
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_STARTUP, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[0]);

    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&f.board, true));
    TEST_ASSERT_EQUAL_UINT(V2_LOCAL_MANUAL, f.board.status.mode);
    TEST_ASSERT_EQUAL_UINT(0, f.board.grant_id);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&f.board, false, 44));
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&f.board, true, 17));
    TEST_ASSERT_EQUAL_UINT(44, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(44, f.physical.duty[1]);
    TEST_ASSERT_EQUAL_UINT(17, f.physical.duty[2]);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_WRONG_GRANT);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&f.board, false));
    TEST_ASSERT_EQUAL_UINT(V2_BOARD_AUTO, f.board.status.mode);
}

static void test_host_auto_rejects_telemetry_captured_before_config_change(void)
{
    fixture_t f;
    v2_record_t stopped = READY;
    stopped.flags = V2_RECORD_STOPPED;
    init(&f, true, &stopped);
    open_session(&f, 0);
    enable_writes(&f);
    healthy(&f, 20);
    TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(4, u32_le(f.tx_data + 12));
    const uint32_t old_ref = f.tx.seq;

    uint8_t bytes[V2_CONFIG_SIZE];
    v2_config_t config = READY.config;
    config.flow_target_ml_min = 2000;
    v2_config_encode(&config, bytes);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT(5, f.flash.config.revision);
    /* Even a late transmit completion must retain the captured revision. */
    controller_v2_telemetry_sent(&f.board, SESSION_ID, old_ref);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_start(&f.board, false));
    f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = 1, .ml_min = 1500};
    healthy(&f, 200);
    const uint32_t grant = acquire(&f, V2_HOST_AUTO);
    healthy(&f, 240);
    TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(5, u32_le(f.tx_data + 12));
    const uint32_t new_ref = f.tx.seq;
    controller_v2_telemetry_sent(&f.board, SESSION_ID, new_ref);

    uint8_t target[16];
    targets(target, grant, old_ref);
    append_u32(target + 4, 5);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_CONFIG_CONFLICT);
    TEST_ASSERT_FALSE(f.board.host_has_target);
    TEST_ASSERT_EQUAL_UINT(200, f.board.leased_ms);
    append_u32(target + 8, new_ref);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_OK);
    TEST_ASSERT_TRUE(f.board.host_has_target);
    TEST_ASSERT_EQUAL_UINT(240, f.board.leased_ms);
}

static void test_host_auto_loop_status_follows_the_applied_target_for_each_loop(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 5);
    open_session(&f, 20);
    f.input.flow = (v2_flow_t){.ml_min = 1000, .quality = V2_VALID, .seq = 1};
    healthy(&f, 40);
    ++f.input.flow.seq;
    healthy(&f, 80);
    for (uint32_t ms = 1000; ms <= 5000; ms += 1000) {
        ++f.input.flow.seq;
        healthy(&f, ms);
    }
    ++f.input.flow.seq;
    healthy(&f, 5100);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_CLOSED, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_FALLBACK, f.board.status.fan_loop);

    enable_writes(&f);
    const uint32_t grant = acquire(&f, V2_HOST_AUTO);
    healthy(&f, 5200);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_RECOVERY, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_FALLBACK, f.board.status.fan_loop);
    TEST_ASSERT_NOT_EQUAL(80, f.physical.duty[0]);

    TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
    const uint32_t ref = f.tx.seq;
    controller_v2_telemetry_sent(&f.board, SESSION_ID, ref);
    uint8_t target[16];
    targets(target, grant, ref);
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_CLOSED, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(80, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_FALLBACK, f.board.status.fan_loop);
    TEST_ASSERT_EQUAL_UINT8(35, f.physical.duty[2]);

    f.input.flow.quality = V2_EXPIRED;
    healthy(&f, 5300);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_FALLBACK, f.board.status.pump_loop);
    f.input.flow.quality = V2_VALID;
    for (uint32_t ms = 5400; ms <= 5600; ms += 100) {
        ++f.input.flow.seq;
        healthy(&f, ms);
    }
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_RECOVERY, f.board.status.pump_loop);
    TEST_ASSERT_NOT_EQUAL(80, f.physical.duty[0]);

    TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
    const uint32_t recovered_ref = f.tx.seq;
    controller_v2_telemetry_sent(&f.board, SESSION_ID, recovered_ref);
    targets(target, grant, recovered_ref);
    target[15] = 4;
    request(&f, V2_SET_TARGETS, target, sizeof(target));
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_OFF, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(7, f.physical.switches);
    const uint8_t before = f.physical.duty[0];
    for (unsigned dt = 100; dt <= 100 * ((before + 4u) / 5u); dt += 100) {
        ++f.input.flow.seq;
        healthy(&f, 5600 + dt);
        if (dt == 100) TEST_ASSERT_EQUAL_UINT8(before - 5, f.physical.duty[0]);
    }
    TEST_ASSERT_EQUAL_UINT8(4, f.physical.switches);
}

static void test_manual_zero_ramps_until_the_switch_is_opened(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 0);
    open_session(&f, 10);
    enable_writes(&f);
    const uint32_t grant = acquire(&f, V2_HOST_MANUAL);
    v2_output_t target = {{70, 55, 30}, 7};
    TEST_ASSERT_EQUAL_UINT(V2_OK, v2_targets(&f.board, grant, 4, 0, &target));
    target.duty[0] = 0;
    TEST_ASSERT_EQUAL_UINT(V2_OK, v2_targets(&f.board, grant, 4, 0, &target));
    healthy(&f, 110);
    TEST_ASSERT_EQUAL_UINT(65, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    target.switches = 6;
    TEST_ASSERT_EQUAL_UINT(V2_OK, v2_targets(&f.board, grant, 4, 0, &target));
    TEST_ASSERT_EQUAL_UINT(0, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(6, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(55, f.physical.duty[1]);
    TEST_ASSERT_EQUAL_UINT(30, f.physical.duty[2]);
}

static void test_local_duty_keeps_the_other_actuator_switches(void)
{
    for (unsigned select_fan = 0; select_fan < 2; ++select_fan) {
        fixture_t f;
        init(&f, true, &READY);
        healthy(&f, 5);
        open_session(&f, 20);
        enable_writes(&f);
        const uint32_t grant = acquire(&f, V2_HOST_MANUAL);
        uint8_t target[16];
        targets(target, grant, 0);
        target[12] = 40;
        target[13] = 40;
        target[14] = 30;
        const uint8_t selected_switches = select_fan ? 4 : 3;
        target[15] = selected_switches;
        request(&f, V2_SET_TARGETS, target, sizeof(target));
        ack(&f, V2_OK);

        TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&f.board, true));
        TEST_ASSERT_EQUAL_UINT(selected_switches, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&f.board, select_fan, 45));
        TEST_ASSERT_EQUAL_UINT(selected_switches, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT8(select_fan ? 40 : 45, f.physical.duty[0]);
        TEST_ASSERT_EQUAL_UINT8(select_fan ? 40 : 45, f.physical.duty[1]);
        TEST_ASSERT_EQUAL_UINT8(select_fan ? 45 : 30, f.physical.duty[2]);
        TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&f.board, select_fan, 0));
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    }
}

static void test_commissioning_save_failure_and_restart(void)
{
    fixture_t f;
    init(&f, true, NULL);
    open_session(&f, 0);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_CHECKING, f.board.status.output_state);
    request(&f, V2_GET_CONFIG, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(V2_CONFIG, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(1, u32_le(f.tx_data + 4));
    TEST_ASSERT_EQUAL_UINT(450, f.flash.config.flow_k_ppl);
    enable_writes(&f);

    v2_config_t config = READY.config;
    config.revision = 1;
    config.temperature_offset_centi_c[0] = -500;
    uint8_t bytes[V2_CONFIG_SIZE];
    v2_config_encode(&config, bytes);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_STATE_BLOCKED);
    request(&f, V2_STOP, NULL, 0);
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, f.flash.flags);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT(2, u32_le(f.tx_data + 9));
    TEST_ASSERT_EQUAL_INT(-500, f.flash.config.temperature_offset_centi_c[0]);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_CONFIG_CONFLICT);

    f.flash_failed = true;
    config.revision = 2;
    config.flow_target_ml_min = 1350;
    v2_config_encode(&config, bytes);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_SAVE_FAILED);
    TEST_ASSERT_EQUAL_UINT(1500, f.board.record.config.flow_target_ml_min);
    TEST_ASSERT_EQUAL_UINT(1500, f.flash.config.flow_target_ml_min);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_STORAGE_ERROR);
    f.flash_failed = false;

    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, false));
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, true));
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_start(&f.board, false));
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    healthy(&f, 20);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    f.flash_failed = true;
    request(&f, V2_STOP, NULL, 0);
    finish_stop(&f);
    ack(&f, V2_SAVE_FAILED);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_RUNNING, f.flash.flags);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);

    const v2_record_t stored = f.flash;
    init(&f, true, &stored);
    healthy(&f, 100);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_CHECKING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, false));
}

static void test_overcurrent_uses_signed_magnitude_for_trip_clear_and_start(void)
{
    static const int32_t readings[] = {-5500, -5001, -5000, -4999, 4999, 5000, 5001, 5500};
    for (unsigned i = 0; i < sizeof(readings) / sizeof(readings[0]); ++i) {
        const int32_t ma = readings[i];
        const bool overcurrent = ma <= -5000 || ma >= 5000;
        fixture_t f;
        init(&f, true, &READY);
        healthy(&f, 10);
        healthy(&f, 15);
        TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
        f.input.current.raw_ma = ma;
        sample_step(&f, 20);
        controller_v2_step(&f.board, 25, &f.input);
        TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
        sample_step(&f, 30);
        TEST_ASSERT_EQUAL_UINT(overcurrent ? 0 : 7, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(overcurrent ? V2_OUTPUT_OCP : V2_OUTPUT_RUNNING, f.board.status.output_state);
        if (overcurrent) TEST_ASSERT_EACH_EQUAL_UINT8(0, f.physical.duty, 3);

        v2_record_t stopped = READY;
        stopped.flags = V2_RECORD_WAIT;
        init(&f, true, &stopped);
        f.input.current.quality = V2_VALID;
        f.input.current.raw_ma = ma;
        sample_step(&f, 5);
        TEST_ASSERT_EQUAL_UINT(overcurrent ? V2_STATE_BLOCKED : V2_OK,
                               controller_v2_start(&f.board, false));

        v2_record_t latched = READY;
        latched.flags = V2_RECORD_OCP;
        init(&f, true, &latched);
        f.input.current.quality = V2_VALID;
        f.input.current.raw_ma = ma;
        sample_step(&f, 5);
        TEST_ASSERT_EQUAL_UINT(overcurrent ? V2_STATE_BLOCKED : V2_OK,
                               controller_v2_clear_ocp(&f.board));
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    }
}

static void test_overcurrent_restarts_after_unavailable_sample(void)
{
    static const struct {
        uint8_t record_flags;
        uint8_t output_state;
        uint8_t switches;
    } cases[] = {
        {V2_RECORD_WAIT, V2_OUTPUT_WAITING, 0},
        {V2_RECORD_STOPPED, V2_OUTPUT_STOPPED, 0},
        {0, V2_OUTPUT_RUNNING, 7},
    };
    for (unsigned i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
        fixture_t f;
        v2_record_t record = READY;
        record.flags = cases[i].record_flags;
        init(&f, true, &record);
        healthy(&f, 5);
        healthy(&f, 10);
        TEST_ASSERT_EQUAL_UINT(cases[i].output_state, f.board.status.output_state);

        f.input.current.raw_ma = 5500;
        sample_step(&f, 100);
        f.input.current.quality = V2_UNAVAILABLE;
        f.input.current.age_ms = 10;
        controller_v2_step(&f.board, 110, &f.input);
        TEST_ASSERT_EQUAL_UINT(cases[i].switches, f.physical.switches);
        TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_CURRENT_READY);

        f.input.current.quality = V2_VALID;
        f.input.current.age_ms = 15;
        controller_v2_step(&f.board, 115, &f.input);
        sample_step(&f, 120);
        TEST_ASSERT_EQUAL_UINT(cases[i].output_state, f.board.status.output_state);
        TEST_ASSERT_EQUAL_UINT(cases[i].switches, f.physical.switches);

        sample_step(&f, 130);
        TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
        TEST_ASSERT_EQUAL_UINT(cases[i].record_flags | V2_RECORD_OCP, f.flash.flags);
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    }
}

static void test_overcurrent_restarts_after_expired_sample_while_waiting(void)
{
    fixture_t f;
    v2_record_t record = READY;
    record.flags = V2_RECORD_WAIT;
    init(&f, true, &record);
    f.input.current.quality = V2_VALID;
    f.input.current.raw_ma = 5500;
    sample_step(&f, 100);
    f.input.current.age_ms = 1900;
    controller_v2_step(&f.board, 2000, &f.input);
    TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_CURRENT_READY);

    sample_step(&f, 3000);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, false));
    sample_step(&f, 3010);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_OCP, f.flash.flags);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
}

static void test_overcurrent_checks_interval_between_samples_across_timer_wrap(void)
{
    static const uint32_t intervals[] = {V2_CURRENT_MAX_AGE_MS + 1u, V2_CURRENT_MAX_AGE_MS};
    const uint32_t first_ms = UINT32_MAX - 200u;
    const uint32_t age_ms = 10u;
    for (unsigned i = 0; i < sizeof(intervals) / sizeof(intervals[0]); ++i) {
        fixture_t f;
        v2_record_t record = READY;
        record.flags = V2_RECORD_WAIT;
        init(&f, true, &record);
        f.input.current.quality = V2_VALID;
        f.input.current.raw_ma = 5500;
        sample_step(&f, first_ms);

        f.input.current.age_ms = age_ms;
        ++f.input.current.seq;
        const uint32_t step_ms = first_ms + intervals[i] + age_ms;
        controller_v2_step(&f.board, step_ms, &f.input);
        TEST_ASSERT_EQUAL_UINT(intervals[i] > V2_CURRENT_MAX_AGE_MS ? V2_OUTPUT_WAITING : V2_OUTPUT_OCP,
                               f.board.status.output_state);
        sample_step(&f, step_ms + 10u);
        TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
        TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_OCP, f.flash.flags);
    }
}

static void tach_step(fixture_t *f, uint32_t ms, unsigned rotating, unsigned valid);

/* Exercise the same independent motor windows after either protection. */
static void restart_after_protection(fixture_t *f, uint32_t start)
{
    f->simulate_startup = true;
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_start(&f->board, false));
    healthy(f, start);
    TEST_ASSERT_EQUAL_UINT(1, f->physical.switches);
    for (unsigned i = 1; i <= 22; ++i) {
        tach_step(f, start + i * 200, 7, 7);
        TEST_ASSERT_EQUAL_UINT(i < 10 ? 1 : i < 20 ? 5 : 7, f->physical.switches);
        TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_CHECKING, f->board.status.output_state);
    }
    f->input.flow = (v2_flow_t){.ml_min = 1500, .seq = start, .quality = V2_VALID};
    healthy(f, start + 4401);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f->board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(7, f->board.power.passed);
}

static void test_current_gap_is_checked_before_accepting_a_recovered_sample(void)
{
    fixture_t f;
    const uint32_t last_ms = UINT32_MAX - 200u;
    init(&f, true, &READY);
    healthy(&f, last_ms - 10u);
    healthy(&f, last_ms);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    f.input.current.quality = V2_EXPIRED;
    f.input.current.age_ms = V2_CURRENT_MAX_AGE_MS;
    controller_v2_step(&f.board, last_ms + V2_CURRENT_MAX_AGE_MS, &f.input);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);

    const uint32_t resumed_ms = last_ms + V2_CURRENT_MAX_AGE_MS + 2u;
    healthy(&f, resumed_ms);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST, f.flash.flags);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_CURRENT_READY);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_CURRENT_LOST);
    healthy(&f, resumed_ms + 2u);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    restart_after_protection(&f, resumed_ms + 4u);
    TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_CURRENT_LOST);
}

static void test_current_gap_uses_sample_time_and_restarts_overcurrent_count(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 10);
    healthy(&f, 20);
    f.input.current.age_ms = 10;
    ++f.input.current.seq;
    controller_v2_step(&f.board, 30 + V2_CURRENT_MAX_AGE_MS, &f.input);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);

    f.input.current.raw_ma = 5100;
    sample_step(&f, 1100);
    sample_step(&f, 1100 + V2_CURRENT_MAX_AGE_MS + 1);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST, f.flash.flags);
    sample_step(&f, 1100 + V2_CURRENT_MAX_AGE_MS + 3);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST | V2_RECORD_OCP, f.flash.flags);
}

static void tach_step(fixture_t *f, uint32_t ms, unsigned rotating, unsigned valid)
{
    f->input.rpm_valid = valid;
    f->input.rpm_window_ms = ms;
    for (unsigned i = 0; i < 3; ++i) f->input.rpm[i] = (rotating & (1u << i)) ? 1500 : 0;
    healthy(f, ms);
}

static void test_overcurrent_loss_and_recovery_require_explicit_start(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 5);
    healthy(&f, 10);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    f.input.current.raw_ma = 5000;
    sample_step(&f, 20);
    controller_v2_step(&f.board, 25, &f.input);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f.board.status.output_state);
    sample_step(&f, 30);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_OCP, f.flash.flags);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);

    const v2_record_t trip = f.flash;
    init(&f, true, &trip);
    healthy(&f, 5);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, true));
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_clear_ocp(&f.board));
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    restart_after_protection(&f, 10);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);

    f.input.current.quality = V2_UNAVAILABLE;
    f.input.current.age_ms = 990;
    controller_v2_step(&f.board, 5401, &f.input);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    f.input.current.age_ms = 1001;
    controller_v2_step(&f.board, 5412, &f.input);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_CURRENT_LOST);
    healthy(&f, 5421);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    restart_after_protection(&f, 5426);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
}

static void test_independent_loops_ambient_recovery_and_protection_precedence(void)
{
    fixture_t f;
    v2_record_t record = READY;
    record.config.temperature_offset_centi_c[V2_TEMP_WATER_IN] = -1000;
    init(&f, true, &record);
    healthy(&f, 5);
    healthy(&f, 10);
    TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(20, f.physical.duty[2]);
    f.input.flow = (v2_flow_t){.ml_min = 1000, .quality = V2_VALID, .seq = 1};
    f.input.temperature[V2_TEMP_WATER_IN] = (v2_temp_t){.value = 3400, .quality = V2_VALID, .seq = 1};
    f.input.temperature[V2_TEMP_WATER_OUT] = (v2_temp_t){.value = 3700, .quality = V2_VALID, .seq = 1};
    f.input.temperature[V2_TEMP_AHT21] = (v2_temp_t){.value = 2800, .quality = V2_VALID, .seq = 1};
    f.input.temperature[V2_TEMP_AMBIENT_PROBE] = (v2_temp_t){.value = 2500, .quality = V2_VALID, .seq = 1};
    healthy(&f, 20);
    healthy(&f, 40);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_STARTUP, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT(V2_AMBIENT_AHT21, f.board.status.ambient_active);
    ++f.input.flow.seq;
    ++f.input.temperature[V2_TEMP_WATER_OUT].seq;
    healthy(&f, 200);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_RECOVERY, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_RECOVERY, f.board.status.fan_loop);
    TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[0]);
    ++f.input.temperature[V2_TEMP_WATER_OUT].seq;
    f.input.flow.age_ms = 2001;
    healthy(&f, 220);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_FALLBACK, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT(40, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_CLOSED, f.board.status.fan_loop);
    f.input.temperature[V2_TEMP_AHT21].quality = V2_UNAVAILABLE;
    healthy(&f, 300);
    TEST_ASSERT_EQUAL_UINT(V2_AMBIENT_DS18B20, f.board.status.ambient_active);
    f.input.temperature[V2_TEMP_AHT21].quality = V2_VALID;
    ++f.input.temperature[V2_TEMP_AHT21].seq;
    healthy(&f, 400);
    ++f.input.temperature[V2_TEMP_AHT21].seq;
    healthy(&f, 900);
    TEST_ASSERT_EQUAL_UINT(V2_AMBIENT_DS18B20, f.board.status.ambient_active);
    healthy(&f, 1400);
    TEST_ASSERT_EQUAL_UINT(V2_AMBIENT_AHT21, f.board.status.ambient_active);

    f.input.temperature[V2_TEMP_WATER_IN].value = 5700;
    healthy(&f, 1450);
    TEST_ASSERT_EQUAL_INT(4700, f.board.status.temperature[V2_TEMP_WATER_IN].value);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FORCE_COOLING);
    TEST_ASSERT_EACH_EQUAL_UINT8(100, f.physical.duty, 3);
    f.input.temperature[V2_TEMP_WATER_IN].value = 4900;
    healthy(&f, 1600);
    for (uint32_t ms = 2100; ms <= 6600; ms += 500) {
        ++f.input.temperature[V2_TEMP_WATER_IN].seq;
        ++f.input.temperature[V2_TEMP_WATER_OUT].seq;
        healthy(&f, ms);
    }
    TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_FORCE_COOLING);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    TEST_ASSERT_EQUAL_UINT8(100, f.physical.duty[0]);

    f.input.temperature[V2_TEMP_WATER_IN].value = 5700;
    healthy(&f, 6650);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FORCE_COOLING);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    finish_stop(&f);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, f.board.status.output_state);
}

static void renew_cooling_test_target(fixture_t *f, uint8_t mode, uint32_t grant, uint8_t pump, uint8_t fan)
{
    if (grant == 0) {
        return;
    }
    uint32_t reference = 0;
    if (mode == V2_HOST_AUTO) {
        TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f->tx.kind);
        reference = f->tx.seq;
        controller_v2_telemetry_sent(&f->board, SESSION_ID, reference);
    }
    uint8_t target[16];
    targets(target, grant, reference);
    target[12] = pump;
    target[13] = pump;
    target[14] = fan;
    request(f, V2_SET_TARGETS, target, sizeof(target));
    ack(f, V2_OK);
}

static void reach_cooling_exit(fixture_t *f, uint8_t mode, uint32_t grant)
{
    f->input.temperature[V2_TEMP_WATER_IN] = (v2_temp_t){.value = 5700, .quality = V2_VALID, .seq = 1};
    f->input.temperature[V2_TEMP_WATER_OUT] = (v2_temp_t){.value = 3700, .quality = V2_VALID, .seq = 1};
    healthy(f, 100);
    renew_cooling_test_target(f, mode, grant, 40, 15);
    TEST_ASSERT_TRUE(f->board.status.flags & V2_FLAG_FORCE_COOLING);
    TEST_ASSERT_EACH_EQUAL_UINT8(100, f->physical.duty, 3);

    f->input.temperature[V2_TEMP_WATER_IN].value = 4900;
    for (uint32_t ms = 600; ms <= 5600; ms += 500) {
        ++f->input.temperature[V2_TEMP_WATER_IN].seq;
        ++f->input.temperature[V2_TEMP_WATER_OUT].seq;
        healthy(f, ms);
        renew_cooling_test_target(f, mode, grant, 40, 15);
    }
    TEST_ASSERT_FALSE(f->board.status.flags & V2_FLAG_FORCE_COOLING);
    TEST_ASSERT_EQUAL_UINT8(mode, f->board.status.mode);
    TEST_ASSERT_EACH_EQUAL_UINT8(100, f->physical.duty, 3);
}

static void test_cooling_exit_decreases_duty_gradually_in_all_modes(void)
{
    for (uint8_t mode = V2_BOARD_AUTO; mode <= V2_HOST_AUTO; ++mode) {
        fixture_t f;
        init(&f, true, &READY);
        healthy(&f, 5);
        f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = 1, .ml_min = 1500};
        open_session(&f, 20);
        enable_writes(&f);

        const bool manual = mode == V2_LOCAL_MANUAL || mode == V2_HOST_MANUAL;
        uint32_t grant = 0;
        if (mode == V2_LOCAL_MANUAL) {
            TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&f.board, true));
            TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&f.board, false, 40));
            TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&f.board, true, 15));
        } else if (mode == V2_HOST_MANUAL || mode == V2_HOST_AUTO) {
            grant = acquire(&f, mode);
        }

        /* Feedback drops after acquisition. Exercise the original fallback exit. */
        f.input.flow.quality = V2_UNAVAILABLE;
        reach_cooling_exit(&f, mode, grant);
        healthy(&f, 5699);
        TEST_ASSERT_EACH_EQUAL_UINT8(100, f.physical.duty, 3);
        for (uint32_t ms = 5700; ms <= 7500; ms += 100) {
            const v2_output_t before = f.physical;
            healthy(&f, ms);
            if (ms % 500 == 0) {
                renew_cooling_test_target(&f, mode, grant, 40, 15);
            }
            for (unsigned channel = 0; channel < 3; ++channel) {
                TEST_ASSERT_UINT8_WITHIN(5, before.duty[channel], f.physical.duty[channel]);
                TEST_ASSERT_TRUE(f.physical.duty[channel] <= before.duty[channel]);
            }
            if (ms == 5700) {
                TEST_ASSERT_EACH_EQUAL_UINT8(95, f.physical.duty, 3);
            }
        }
        TEST_ASSERT_EQUAL_UINT8(mode, f.board.status.mode);
        TEST_ASSERT_EQUAL_UINT8(40, f.physical.duty[0]);
        TEST_ASSERT_EQUAL_UINT8(40, f.physical.duty[1]);
        TEST_ASSERT_EQUAL_UINT8(manual ? 15 : 35, f.physical.duty[2]);
        TEST_ASSERT_EQUAL_UINT8(manual ? V2_LOOP_OFF : V2_LOOP_FALLBACK, f.board.status.fan_loop);
    }
}

static void test_cooling_exit_limits_a_delayed_host_auto_target(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 5);
    f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = 1, .ml_min = 1500};
    open_session(&f, 20);
    enable_writes(&f);
    const uint32_t grant = acquire(&f, V2_HOST_AUTO);
    f.input.flow = (v2_flow_t){.ml_min = 1000, .quality = V2_VALID, .seq = 1};
    f.input.temperature[V2_TEMP_AHT21] = (v2_temp_t){.value = 2800, .quality = V2_VALID, .seq = 1};
    reach_cooling_exit(&f, V2_HOST_AUTO, grant);

    ++f.input.flow.seq;
    ++f.input.temperature[V2_TEMP_WATER_OUT].seq;
    healthy(&f, 5700);
    renew_cooling_test_target(&f, V2_HOST_AUTO, grant, 100, 100);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_CLOSED, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_CLOSED, f.board.status.fan_loop);
    TEST_ASSERT_EACH_EQUAL_UINT8(100, f.physical.duty, 3);

    ++f.input.flow.seq;
    healthy(&f, 6200);
    renew_cooling_test_target(&f, V2_HOST_AUTO, grant, 40, 100);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_RECOVERY, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(100, f.physical.duty[0]);
    healthy(&f, 6300);
    TEST_ASSERT_EQUAL_UINT8(V2_LOOP_RECOVERY, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT8(95, f.physical.duty[0]);
}

static void test_cooling_exit_preserves_immediate_off_requests(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 5);
    healthy(&f, 20);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_mode(&f.board, true));
    reach_cooling_exit(&f, V2_LOCAL_MANUAL, 0);
    healthy(&f, 5700);
    TEST_ASSERT_EACH_EQUAL_UINT8(95, f.physical.duty, 3);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_local_duty(&f.board, true, 0));
    TEST_ASSERT_EQUAL_UINT8(0, f.physical.duty[2]);
    TEST_ASSERT_EQUAL_UINT8(3, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT8(95, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT8(95, f.physical.duty[1]);

    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    finish_stop(&f);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EACH_EQUAL_UINT8(0, f.physical.duty, 3);
}

static void test_shared_profile_vectors_cover_capped_integration_saturation_and_reentry(void)
{
    v2_record_t record = READY;
    record.config.flow_target_ml_min = 5000;
    fixture_t f;
    init(&f, true, &record);
    healthy(&f, 5);
    healthy(&f, 20);

    FILE *vectors = fopen("../../tests/fixtures/control-profile-2.csv", "r");
    TEST_ASSERT_NOT_NULL(vectors);
    char row[100];
    unsigned rows = 0;
    while (fgets(row, sizeof(row), vectors)) {
        if (row[0] == '#') {
            continue;
        }
        unsigned ms, seq, flow, expected;
        TEST_ASSERT_EQUAL_INT(4, sscanf(row, "%u,%u,%u,%*u,%u", &ms, &seq, &flow, &expected));
        /* Sample current between the sparse flow updates without advancing the flow sequence. */
        while (ms > f.board.now_ms + V2_CURRENT_MAX_AGE_MS) {
            f.input.flow.age_ms += V2_CURRENT_MAX_AGE_MS;
            healthy(&f, f.board.now_ms + V2_CURRENT_MAX_AGE_MS);
        }
        f.input.flow = (v2_flow_t){.ml_min = flow, .quality = flow ? V2_VALID : V2_UNAVAILABLE, .seq = seq};
        healthy(&f, ms);
        TEST_ASSERT_EQUAL_UINT8_MESSAGE(expected, f.physical.duty[0], row);
        TEST_ASSERT_EQUAL_UINT8_MESSAGE(expected, f.physical.duty[1], row);
        ++rows;
    }
    fclose(vectors);
    TEST_ASSERT_NOT_EQUAL(0, rows);
}

static void test_provisional_profile_interlock_and_timer_wrap(void)
{
    fixture_t f;
    init(&f, false, &READY);
    healthy(&f, 10);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, true));
    TEST_ASSERT_EQUAL_UINT(0, f.save_count);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);

    init(&f, true, &READY);
    healthy(&f, UINT32_MAX - 200);
    open_session(&f, UINT32_MAX - 100);
    enable_writes(&f);
    (void)acquire(&f, V2_HOST_MANUAL);
    healthy(&f, 100);
    TEST_ASSERT_EQUAL_UINT(V2_HOST_MANUAL, f.board.status.mode);
    healthy(&f, 1000);
    healthy(&f, 1900);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_BOARD_AUTO, f.board.status.mode);
    TEST_ASSERT_EQUAL_UINT(0, f.board.grant_id);
}

static void test_no_flow_fallback_survives_a_full_uptime_wrap_until_restart(void)
{
    fixture_t f;
    init(&f, true, &READY);
    const uint32_t start = 100;
    healthy(&f, start);
    for (uint32_t elapsed = 1000; elapsed < 5000; elapsed += 1000) {
        healthy(&f, start + elapsed);
    }
    healthy(&f, start + 4999);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_STARTUP, f.board.status.pump_loop);
    TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_NO_FLOW);
    healthy(&f, start + 5000);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_FALLBACK, f.board.status.pump_loop);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);

    /* Keep current samples continuous throughout the entire 32-bit uptime cycle. */
    const uint64_t rollover = UINT64_C(1) << 32;
    for (uint64_t elapsed = 6000; elapsed < rollover; elapsed += 1000) {
        healthy(&f, start + (uint32_t)elapsed);
    }
    healthy(&f, start - 1u);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    healthy(&f, start);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_FALLBACK, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_FALLBACK, f.board.status.fan_loop);
    TEST_ASSERT_EQUAL_UINT(40, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);

    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    finish_stop(&f);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_start(&f.board, false));
    healthy(&f, f.board.now_ms + 2);
    TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_NO_FLOW);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_STARTUP, f.board.status.pump_loop);
    TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[0]);
}

static void test_bootsel_refuses_a_stop_that_failed_to_persist(void)
{
    fixture_t f;
    init(&f, true, &READY);
    open_session(&f, 100);
    enable_writes(&f);
    f.flash_failed = true;
    request(&f, V2_STOP, NULL, 0);
    ack(&f, V2_SAVE_FAILED);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, f.board.status.output_state);
    request(&f, V2_ENTER_BOOTSEL, NULL, 0);
    ack(&f, V2_STATE_BLOCKED);
    TEST_ASSERT_FALSE(f.board.bootsel_pending);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
}

static void test_bootsel_preserves_overcurrent_latched_at_a_persisted_stop(void)
{
    fixture_t f;
    v2_record_t latched = READY;
    latched.flags = V2_RECORD_OCP;
    init(&f, true, &latched);
    open_session(&f, 100);
    request(&f, V2_ENTER_BOOTSEL, NULL, 0);
    ack(&f, V2_NO_PERMISSION);
    enable_writes(&f);
    request(&f, V2_ENTER_BOOTSEL, NULL, 0);
    ack(&f, V2_STATE_BLOCKED);
    TEST_ASSERT_FALSE(f.board.bootsel_pending);

    request(&f, V2_STOP, NULL, 0);
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_OCP | V2_RECORD_STOPPED, f.flash.flags);

    f.tx_busy = true;
    request(&f, V2_ENTER_BOOTSEL, NULL, 0);
    TEST_ASSERT_TRUE(f.board.bootsel_pending);
    TEST_ASSERT_TRUE(f.board.reply_pending);
    f.tx_busy = false;
    healthy(&f, 120);
    ack(&f, V2_OK);
    TEST_ASSERT_FALSE(f.board.reply_pending);

    const unsigned tx_count = f.tx_count;
    request(&f, V2_CLEAR_OCP, NULL, 0);
    healthy(&f, 150);
    TEST_ASSERT_EQUAL_UINT(tx_count, f.tx_count);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_OCP | V2_RECORD_STOPPED, f.flash.flags);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EACH_EQUAL_UINT8(0, f.physical.duty, 3);

    fixture_t rebooted;
    init(&rebooted, true, &f.flash);
    healthy(&rebooted, 30);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, rebooted.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(0, rebooted.physical.switches);
    TEST_ASSERT_EACH_EQUAL_UINT8(0, rebooted.physical.duty, 3);
}

static void calibration_action(fixture_t *f, uint8_t action, uint32_t revision)
{
    uint8_t data[7] = {action};
    append_u32(data + 1, revision);
    if (action == V2_CALIBRATION_BEGIN) {
        data[5] = (uint8_t)3000;
        data[6] = (uint8_t)(3000 >> 8);
    }
    request(f, V2_SET_TEMPERATURE_CALIBRATION, data, sizeof(data));
}

static void calibration_flags(const fixture_t *f, uint8_t flags)
{
    TEST_ASSERT_EQUAL_UINT(V2_TEMPERATURE_CALIBRATION, f->tx.kind);
    TEST_ASSERT_EQUAL_UINT(28, f->tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(f->request_seq, u32_le(f->tx_data));
    TEST_ASSERT_EQUAL_UINT(flags, f->tx_data[8]);
}

static v2_record_t calibration_record(void)
{
    v2_record_t record = READY;
    const uint8_t roms[3][8] = {
        {0x28, 1, 0, 0, 0, 0, 0, 0x29},
        {0x28, 2, 0, 0, 0, 0, 0, 0x70},
        {0x28, 3, 0, 0, 0, 0, 0, 0x47},
    };
    memcpy(record.config.probe_rom, roms, sizeof(roms));
    record.config.temperature_offset_centi_c[0] = 120;
    record.config.temperature_offset_centi_c[1] = -130;
    record.config.temperature_offset_centi_c[2] = 25;
    return record;
}

static void bath_reading(fixture_t *f, int16_t reference, int16_t noise)
{
    const int32_t centered = reference - 4100;
    const int32_t quadratic = centered * centered / 36000;
    const int16_t values[] = {
        (int16_t)(reference - (45 + quadratic) + noise),
        (int16_t)(reference + (55 + quadratic / 2) - noise),
        (int16_t)(reference - 25),
    };
    const uint32_t batch = f->input.temperature_batch[0] + 1;
    for (unsigned i = 0; i < V2_CALIBRATION_PROBE_COUNT; ++i) {
        f->input.temperature_batch[i] = batch;
        f->input.temperature[i] = (v2_temp_t){values[i], V2_VALID, 0, batch};
    }
}

static void cool_bath(fixture_t *f, int16_t high, int16_t low, uint32_t ms, int noise)
{
    for (int16_t reference = high; reference >= low; reference -= 3) {
        bath_reading(f, reference, reference % 2 ? noise : -noise);
        healthy(f, ms);
        ms += 4000;
    }
}

static void test_cup_calibration_saves_both_curves_once_and_keeps_failure_atomic(void)
{
    fixture_t f;
    v2_record_t record = calibration_record();
    init(&f, true, &record);
    open_session(&f, 100);
    calibration_action(&f, V2_CALIBRATION_BEGIN, 4);
    ack(&f, V2_NO_PERMISSION);
    enable_writes(&f);
    calibration_action(&f, V2_CALIBRATION_BEGIN, 4);
    ack(&f, V2_STATE_BLOCKED);
    request(&f, V2_STOP, NULL, 0);
    ack(&f, V2_OK);
    calibration_action(&f, V2_CALIBRATION_BEGIN, 3);
    ack(&f, V2_CONFIG_CONFLICT);
    calibration_action(&f, V2_CALIBRATION_BEGIN, 4);
    calibration_flags(&f, V2_CALIBRATION_BOUND | V2_CALIBRATION_COLLECTING | V2_CALIBRATION_SETTLING);
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    ack(&f, V2_CALIBRATION_NEEDS_SAMPLES);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, false));

    for (uint32_t ms = 33000; ms <= 117000; ms += 4000) {
        bath_reading(&f, 5500, 0);
        healthy(&f, ms);
    }
    const uint16_t samples = f.board.temperature_calibration.samples;
    TEST_ASSERT_GREATER_THAN_UINT(0, samples);
    healthy(&f, 117001);
    TEST_ASSERT_EQUAL_UINT(samples, f.board.temperature_calibration.samples);
    bath_reading(&f, 5500, 0);
    --f.input.temperature_batch[2];
    healthy(&f, 117002);
    bath_reading(&f, 5500, 0);
    f.input.temperature[1].quality = V2_UNAVAILABLE;
    healthy(&f, 117003);
    TEST_ASSERT_EQUAL_UINT(samples, f.board.temperature_calibration.samples);

    cool_bath(&f, 5498, 3400, 121000, 2);
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    ack(&f, V2_CALIBRATION_NEEDS_SAMPLES);
    cool_bath(&f, 3398, 3101, f.board.now_ms + 4000, 2);
    uint32_t tail_ms = f.board.now_ms + 4000;
    for (int16_t reference = 3100; reference >= 3000; --reference) {
        bath_reading(&f, reference, 0);
        healthy(&f, tail_ms);
        tail_ms += 4000;
    }
    for (unsigned i = 0; i < 7; ++i) {
        bath_reading(&f, 3000, 0);
        healthy(&f, tail_ms);
        tail_ms += 4000;
    }
    request(&f, V2_GET_TEMPERATURE_CALIBRATION, NULL, 0);
    calibration_flags(&f, V2_CALIBRATION_BOUND | V2_CALIBRATION_COLLECTING | V2_CALIBRATION_READY);
    f.flash_failed = true;
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    ack(&f, V2_SAVE_FAILED);
    TEST_ASSERT_EQUAL_UINT(4, f.board.record.config.revision);
    TEST_ASSERT_EQUAL_INT(0, f.board.record.water_curve[0].raw_max);
    TEST_ASSERT_TRUE(f.board.temperature_calibration.collecting);
    f.flash_failed = false;
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    calibration_flags(&f, V2_CALIBRATION_BOUND | V2_CALIBRATION_SAVED);
    const unsigned count = f.save_count;
    --f.request_seq;
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    calibration_flags(&f, V2_CALIBRATION_BOUND | V2_CALIBRATION_SAVED);
    TEST_ASSERT_EQUAL_UINT(count, f.save_count);
    record = f.flash;
    TEST_ASSERT_EQUAL_UINT(5, record.config.revision);
    TEST_ASSERT_GREATER_THAN_INT(0, record.water_curve[0].coefficient[2]);
    TEST_ASSERT_LESS_THAN_INT(0, record.water_curve[1].coefficient[2]);

    init(&f, true, &record);
    bath_reading(&f, 4150, 0);
    healthy(&f, 100);
    TEST_ASSERT_INT_WITHIN(8, 4150, f.board.status.temperature[0].value);
    TEST_ASSERT_INT_WITHIN(8, 4150, f.board.status.temperature[1].value);
    TEST_ASSERT_EQUAL_INT(4150, f.board.status.temperature[2].value);
    open_session(&f, 101);
    enable_writes(&f);
    uint8_t config[V2_CONFIG_SIZE];
    record.config.flow_target_ml_min = 1700;
    v2_config_encode(&record.config, config);
    request(&f, V2_WRITE_CONFIG, config, sizeof(config));
    ack(&f, V2_OK);
    TEST_ASSERT_NOT_EQUAL(0, f.flash.water_curve[0].raw_max);
    memcpy(record.config.probe_rom[0], record.config.probe_rom[3], 8);
    record.config.revision = 6;
    v2_config_encode(&record.config, config);
    request(&f, V2_WRITE_CONFIG, config, sizeof(config));
    ack(&f, V2_OK);
    TEST_ASSERT_EQUAL_INT(0, f.flash.water_curve[0].raw_max);
    TEST_ASSERT_EQUAL_INT(0, f.flash.water_curve[1].raw_max);
}

static void test_cup_calibration_rejects_noisy_fit_and_ends_with_the_session(void)
{
    fixture_t f;
    v2_record_t record = calibration_record();
    record.flags = V2_RECORD_STOPPED;
    init(&f, true, &record);
    open_session(&f, 100);
    enable_writes(&f);
    calibration_action(&f, V2_CALIBRATION_BEGIN, 4);
    cool_bath(&f, 5450, 2650, 34000, 35);
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    ack(&f, V2_CALIBRATION_BAD_FIT);
    TEST_ASSERT_EQUAL_UINT(0, f.save_count);
    controller_v2_link(&f.board, false);
    TEST_ASSERT_FALSE(f.board.temperature_calibration.collecting);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, f.board.status.output_state);
}

static void test_cup_calibration_drops_fast_cooling_and_counts_only_usable_bins(void)
{
    fixture_t f;
    v2_record_t record = calibration_record();
    record.flags = V2_RECORD_STOPPED;
    init(&f, true, &record);
    open_session(&f, 100);
    enable_writes(&f);
    calibration_action(&f, V2_CALIBRATION_BEGIN, 4);
    for (unsigned i = 0; i < 300; ++i) {
        bath_reading(&f, (int16_t)(6000 - 12 * i), 0);
        healthy(&f, 34000 + 1000 * i);
    }
    request(&f, V2_GET_TEMPERATURE_CALIBRATION, NULL, 0);
    calibration_flags(&f, V2_CALIBRATION_BOUND | V2_CALIBRATION_COLLECTING |
                          V2_CALIBRATION_WAITING_FOR_SLOW_COOLING);
    TEST_ASSERT_EQUAL_UINT(0, f.board.temperature_calibration.samples);
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    ack(&f, V2_CALIBRATION_NEEDS_SAMPLES);

    /* Total received is 120, but only the 20 qualified bins contain data for fitting. */
    f.board.temperature_calibration.samples = 120;
    for (unsigned i = 26; i < 46; ++i) {
        f.board.temperature_calibration.bins[i].count = 4;
        f.board.temperature_calibration.bins[i].reference_min = (int16_t)(i * 100);
    }
    for (unsigned i = 50; i < 70; ++i) {
        f.board.temperature_calibration.bins[i].count = 2;
    }
    request(&f, V2_GET_TEMPERATURE_CALIBRATION, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(80, f.tx_data[9]);
    calibration_action(&f, V2_CALIBRATION_SAVE, 4);
    ack(&f, V2_CALIBRATION_NEEDS_SAMPLES);
}

static void change_tuning(fixture_t *f, uint8_t action, uint32_t revision, const v2_tuning_t *settings)
{
    uint8_t payload[5u + V2_TUNING_SIZE] = {action};
    append_u32(payload + 1, revision);
    if (settings) v2_tuning_encode(settings, payload + 5);
    request(f, V2_SET_TUNING, payload, settings ? sizeof(payload) : 5u);
}

static void test_tuning_is_reversible_session_scoped_and_saves_only_stopped(void)
{
    fixture_t f;
    init(&f, true, &READY);
    open_session(&f, 0);
    healthy(&f, 10);
    v2_tuning_t candidate = *controller_v2_tuning(&f.board);
    candidate.water_count = 2;
    candidate.water[0] = (v2_water_point_t){3000, {40, 30}};
    candidate.water[1] = (v2_water_point_t){4000, {70, 60}};
    f.input.temperature[0] = (v2_temp_t){3500, V2_VALID, 0, 1};
    change_tuning(&f, 1, 4, &candidate);
    ack(&f, V2_NO_PERMISSION);
    enable_writes(&f);
    change_tuning(&f, 1, 5, &candidate);
    ack(&f, V2_CONFIG_CONFLICT);
    const unsigned save_count = f.save_count;
    change_tuning(&f, 1, 4, &candidate);
    TEST_ASSERT_EQUAL_UINT(V2_TUNING, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(2, f.tx.payload[8]);
    TEST_ASSERT_EQUAL_UINT(save_count, f.save_count);
    healthy(&f, 20);
    TEST_ASSERT_EQUAL_UINT(55, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(45, f.physical.duty[2]);
    change_tuning(&f, 3, 4, &candidate);
    ack(&f, V2_STATE_BLOCKED);
    healthy(&f, 1000);
    healthy(&f, 2000);
    healthy(&f, 2510);
    TEST_ASSERT_FALSE(f.board.tuning_active);
    TEST_ASSERT_EQUAL_UINT(0, controller_v2_tuning(&f.board)->water_count);
    change_tuning(&f, 1, 4, &candidate);
    TEST_ASSERT_TRUE(f.board.tuning_active);
    controller_v2_link(&f.board, false);
    TEST_ASSERT_FALSE(f.board.tuning_active);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    finish_stop(&f);
    f.request_seq = 0;
    open_session(&f, f.board.now_ms + 10);
    enable_writes(&f);
    candidate.flow_stop_ms = 3000;
    change_tuning(&f, 3, 4, &candidate);
    TEST_ASSERT_EQUAL_UINT(V2_TUNING, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(5, f.flash.config.revision);
    TEST_ASSERT_TRUE(f.flash.tuning_saved);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, f.board.status.output_state);
    TEST_ASSERT_EACH_EQUAL_UINT8(0, f.physical.duty, 3);
    v2_config_t low = f.flash.config;
    uint8_t bytes[V2_CONFIG_SIZE];
    low.flow_target_ml_min = 40; /* 3.33 s per pulse at 450 pulses/L. */
    v2_config_encode(&low, bytes);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_BAD_PAYLOAD);
    low.flow_target_ml_min = 50;
    v2_config_encode(&low, bytes);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_OK);
    candidate.flow_stop_ms = 0; /* Default 2 s is shorter than the 2.67 s pulse period. */
    change_tuning(&f, 3, 6, &candidate);
    ack(&f, V2_BAD_PAYLOAD);
    TEST_ASSERT_EQUAL_UINT(6, f.flash.config.revision);
    TEST_ASSERT_EQUAL_UINT(3000, controller_v2_tuning(&f.board)->flow_stop_ms);
}

static void test_default_flow_window_checks_new_writes_but_loads_legacy_records(void)
{
    fixture_t f;
    v2_record_t legacy = READY;
    legacy.flags = V2_RECORD_STOPPED;
    legacy.config.flow_target_ml_min = 50;
    init(&f, true, &legacy);
    open_session(&f, 0);
    enable_writes(&f);
    TEST_ASSERT_EQUAL_UINT(50, f.board.record.config.flow_target_ml_min);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, f.board.status.output_state);

    uint8_t bytes[V2_CONFIG_SIZE];
    v2_config_t config = legacy.config;
    config.flow_k_ppl = 600; /* Exactly one pulse every 2 s is not fast enough. */
    v2_config_encode(&config, bytes);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_BAD_PAYLOAD);
    TEST_ASSERT_EQUAL_UINT(0, f.save_count);
    config.flow_target_ml_min = 51;
    v2_config_encode(&config, bytes);
    request(&f, V2_WRITE_CONFIG, bytes, sizeof(bytes));
    ack(&f, V2_OK);
}

static void test_forced_cooling_cancels_trial_on_the_first_hot_sample(void)
{
    fixture_t f;
    init(&f, true, &READY);
    open_session(&f, 0);
    enable_writes(&f);
    healthy(&f, 10);
    const unsigned saves = f.save_count;
    v2_tuning_t trial = *controller_v2_tuning(&f.board);
    trial.maximum[1] = 65;
    change_tuning(&f, 1, 4, &trial);
    TEST_ASSERT_TRUE(f.board.tuning_active);
    f.input.temperature[V2_TEMP_WATER_IN] = (v2_temp_t){5501, V2_VALID, 0, 1};
    healthy(&f, 20);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FORCE_COOLING);
    TEST_ASSERT_EACH_EQUAL_UINT8(100, f.physical.duty, 3);
    request(&f, V2_GET_TUNING, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(V2_TUNING, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(0, f.tx.payload[8] & 2u);
    TEST_ASSERT_EQUAL_UINT(100, controller_v2_tuning(&f.board)->maximum[1]);
    TEST_ASSERT_EQUAL_UINT(saves, f.save_count);
    change_tuning(&f, 1, 4, &trial);
    ack(&f, V2_STATE_BLOCKED);
}

static void init_fan_recovery(fixture_t *f)
{
    v2_record_t settings = READY;
    init(f, true, &settings);
    settings.tuning = *controller_v2_tuning(&f->board);
    settings.tuning_saved = true;
    settings.tuning.minimum[1] = 22;
    settings.tuning.fan_start_duty = 50;
    settings.tuning.fan_fault_duty = 75;
    settings.tuning.fan_retries = 2;
    settings.tuning.fan_spinup_ms = 400;
    settings.tuning.fan_retry_ms = 200;
    settings.tuning.fall_pct_s[1] = 10;
    init(f, true, &settings);
}

static void test_fan_restart_exhausts_attempts_and_protection_cuts_the_fault_duty(void)
{
    fixture_t f;
    init_fan_recovery(&f);
    healthy(&f, 10);
    healthy(&f, 20);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FAN_TACH_LOST);
    TEST_ASSERT_EQUAL_UINT(0, f.board.fan_attempts);
    f.input.rpm_valid = 4;
    healthy(&f, 220);
    TEST_ASSERT_EQUAL_UINT(50, f.physical.duty[2]);
    healthy(&f, 620);
    healthy(&f, 820);
    TEST_ASSERT_EQUAL_UINT(2, f.board.fan_attempts);
    healthy(&f, 1220);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FAN_STALL);
    TEST_ASSERT_EQUAL_UINT(75, f.physical.duty[2]);
    f.input.rpm_valid = 0;
    healthy(&f, 1300);
    TEST_ASSERT_EQUAL_UINT(75, f.physical.duty[2]);
    f.input.current.raw_ma = 5200;
    sample_step(&f, 1302);
    sample_step(&f, 1304);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EACH_EQUAL_UINT8(0, f.physical.duty, 3);
}

static void test_trial_changes_and_rollback_preserve_fan_retry_budget_and_fault(void)
{
    fixture_t f;
    init_fan_recovery(&f);
    open_session(&f, 0);
    enable_writes(&f);
    f.input.rpm_valid = 4;
    healthy(&f, 20);
    healthy(&f, 420);
    TEST_ASSERT_EQUAL_UINT(1, f.board.fan_attempts);
    v2_tuning_t trial = *controller_v2_tuning(&f.board);
    ++trial.gains[0];
    change_tuning(&f, 1, 4, &trial);
    TEST_ASSERT_EQUAL_UINT(V2_TUNING, f.tx.kind);
    healthy(&f, 620);
    TEST_ASSERT_EQUAL_UINT(2, f.board.fan_attempts);
    healthy(&f, 1020);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FAN_STALL);
    TEST_ASSERT_EQUAL_UINT(75, f.physical.duty[2]);

    for (uint32_t ms = 1520; ms <= 3020; ms += 500) {
        ++trial.gains[0];
        change_tuning(&f, 1, 4, &trial);
        TEST_ASSERT_EQUAL_UINT(V2_TUNING, f.tx.kind);
        TEST_ASSERT_EQUAL_UINT(2, f.tx_data[9]);
        TEST_ASSERT_BITS_HIGH(1, f.tx_data[10]);
        healthy(&f, ms);
        TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FAN_STALL);
        TEST_ASSERT_EQUAL_UINT(75, f.physical.duty[2]);
    }
    change_tuning(&f, 2, 4, NULL);
    TEST_ASSERT_EQUAL_UINT(V2_TUNING, f.tx.kind);
    healthy(&f, 3022);
    TEST_ASSERT_FALSE(f.board.tuning_active);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FAN_STALL);
    TEST_ASSERT_EQUAL_UINT(75, f.physical.duty[2]);
    change_tuning(&f, 1, 4, &trial);
    TEST_ASSERT_TRUE(f.board.tuning_active);
    for (uint32_t ms = 3522; ms <= 5522; ms += 500) {
        healthy(&f, ms);
    }
    TEST_ASSERT_FALSE(f.board.tuning_active);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FAN_STALL);
    TEST_ASSERT_EQUAL_UINT(2, f.board.fan_attempts);
    TEST_ASSERT_EQUAL_UINT(75, f.physical.duty[2]);
    f.input.rpm[2] = 900;
    healthy(&f, 5622);
    TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_FAN_STALL);
    TEST_ASSERT_EQUAL_UINT(0, f.board.fan_attempts);
    TEST_ASSERT_EQUAL_UINT(74, f.physical.duty[2]);
}

static void test_fan_restart_returns_from_applied_duty_at_the_configured_rate(void)
{
    fixture_t f;
    init_fan_recovery(&f);
    healthy(&f, 10);
    f.input.temperature[V2_TEMP_WATER_OUT] = (v2_temp_t){3200, V2_VALID, 0, 1};
    f.input.temperature[V2_TEMP_AHT21] = (v2_temp_t){2500, V2_VALID, 0, 1};
    healthy(&f, 20);
    ++f.input.temperature[V2_TEMP_WATER_OUT].seq;
    healthy(&f, 120);
    ++f.input.temperature[V2_TEMP_WATER_OUT].seq;
    healthy(&f, 220);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_CLOSED, f.board.status.fan_loop);
    TEST_ASSERT_EQUAL_UINT(22, f.physical.duty[2]);
    f.input.rpm_valid = 4;
    healthy(&f, 320);
    TEST_ASSERT_EQUAL_UINT(50, f.physical.duty[2]);
    healthy(&f, 720);
    TEST_ASSERT_EQUAL_UINT(22, f.physical.duty[2]);
    healthy(&f, 920);
    TEST_ASSERT_EQUAL_UINT(50, f.physical.duty[2]);
    f.input.rpm[2] = 900;
    for (uint32_t step = 1; step <= 29; ++step) {
        ++f.input.temperature[V2_TEMP_WATER_OUT].seq;
        healthy(&f, 920 + step * 100);
        TEST_ASSERT_EQUAL_UINT(step < 28 ? 50 - step : 22, f.physical.duty[2]);
        TEST_ASSERT_EQUAL_UINT(0, f.board.fan_attempts);
    }
}

static void test_fan_leaves_fault_duty_smoothly_without_temperature_feedback(void)
{
    fixture_t f;
    init_fan_recovery(&f);
    healthy(&f, 10);
    for (uint32_t ms = 1000; ms <= 5000; ms += 1000) {
        healthy(&f, ms);
    }
    f.input.rpm_valid = 4;
    healthy(&f, 5100);
    healthy(&f, 5500);
    healthy(&f, 5700);
    healthy(&f, 6100);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FAN_STALL);
    TEST_ASSERT_EQUAL_UINT(75, f.physical.duty[2]);
    f.input.rpm[2] = 900;
    healthy(&f, 6200);
    TEST_ASSERT_FALSE(f.board.status.flags & V2_FLAG_FAN_STALL);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_FALLBACK, f.board.status.fan_loop);
    TEST_ASSERT_EQUAL_UINT(74, f.physical.duty[2]);
    healthy(&f, 6300);
    TEST_ASSERT_EQUAL_UINT(73, f.physical.duty[2]);
}

static void test_fan_calibration_measures_repeated_starts_and_never_writes_flash(void)
{
    fixture_t f;
    init(&f, true, &READY);
    open_session(&f, 0);
    enable_writes(&f);
    f.input.flow = (v2_flow_t){.ml_min = 1500, .quality = V2_VALID, .seq = 1};
    f.input.temperature[0] = (v2_temp_t){3000, V2_VALID, 0, 1};
    f.input.temperature[1] = (v2_temp_t){3100, V2_VALID, 0, 1};
    f.input.rpm_valid = 4;
    healthy(&f, 10);
    const unsigned save_count = f.save_count;
    const uint8_t start[11] = {1, 4, 0, 0, 0, 50, 10, 0x90, 0x01, 0x94, 0x11};
    request(&f, V2_FAN_CALIBRATION, start, sizeof(start));
    TEST_ASSERT_EQUAL_UINT(V2_TUNING, f.tx.kind);
    bool rotating = false;
    for (uint32_t time = 110; time < 22000 && f.board.fan_calibration.phase < 5; time += 100) {
        if (f.physical.duty[2] >= 30) rotating = true;
        else if (f.physical.duty[2] < 20) rotating = false;
        f.input.rpm[2] = rotating ? 900 : 0;
        healthy(&f, time);
        if ((time - 110u) % 800u == 0) request(&f, V2_FAN_CALIBRATION, start, sizeof(start));
        TEST_ASSERT_EQUAL_UINT(3, f.physical.switches & 3u);
    }
    TEST_ASSERT_EQUAL_UINT(5, f.board.fan_calibration.phase);
    TEST_ASSERT_EQUAL_UINT(3, f.board.fan_calibration.runs);
    TEST_ASSERT_EQUAL_UINT(30, f.board.fan_calibration.starting);
    TEST_ASSERT_EQUAL_UINT(20, f.board.fan_calibration.sustaining);
    TEST_ASSERT_EQUAL_UINT(save_count, f.save_count);
    TEST_ASSERT_FALSE(f.board.record.tuning_saved);
}

static void test_stop_keeps_protection_active_and_survives_disconnect(void)
{
    for (unsigned cause = 0; cause < 3; ++cause) {
        fixture_t f;
        init(&f, true, &READY);
        const uint32_t start = UINT32_MAX - 40;
        healthy(&f, start - 10);
        open_session(&f, start);
        enable_writes(&f);
        const uint32_t grant = acquire(&f, V2_HOST_MANUAL);
        const v2_output_t target = {{100, 80, 50}, 5};
        TEST_ASSERT_EQUAL_UINT(V2_OK, v2_targets(&f.board, grant, 4, 0, &target));
        TEST_ASSERT_EQUAL_UINT(5, f.physical.switches);
        request(&f, V2_STOP, NULL, 0);
        healthy(&f, start + 100);
        TEST_ASSERT_EQUAL_UINT(5, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(95, f.physical.duty[0]);
        TEST_ASSERT_EQUAL_UINT(0, f.physical.duty[1]);
        TEST_ASSERT_EQUAL_UINT(45, f.physical.duty[2]);
        TEST_ASSERT_EQUAL_UINT(V2_TELEMETRY, f.tx.kind);
        TEST_ASSERT_EQUAL_UINT(95, f.tx_data[16]);
        TEST_ASSERT_EQUAL_UINT(0, f.board.grant_id);
        if (cause == 0) {
            f.input.current.raw_ma = 5000;
            sample_step(&f, start + 101);
            TEST_ASSERT_EQUAL_UINT(5, f.physical.switches);
            sample_step(&f, start + 103);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED | V2_RECORD_OCP, f.flash.flags);
            ack(&f, V2_OK);
        } else if (cause == 1) {
            f.input.current.quality = V2_UNAVAILABLE;
            sample_step(&f, start + 1101);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED | V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST, f.flash.flags);
            ack(&f, V2_OK);
        } else {
            controller_v2_link(&f.board, false);
            const unsigned sends = f.tx_count;
            healthy(&f, start + 590);
            TEST_ASSERT_EQUAL_UINT(90, f.physical.duty[0]);
            finish_stop(&f);
            TEST_ASSERT_EQUAL_UINT(sends, f.tx_count);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, f.flash.flags);
        }
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        TEST_ASSERT_FALSE(f.board.stopping);
    }
}

static void test_full_duty_stop_takes_two_seconds_before_ack(void)
{
    fixture_t f;
    init(&f, true, &READY);
    healthy(&f, 0);
    open_session(&f, 10);
    enable_writes(&f);
    const uint32_t grant = acquire(&f, V2_HOST_MANUAL);
    const v2_output_t target = {{100, 100, 100}, 7};
    TEST_ASSERT_EQUAL_UINT(V2_OK, v2_targets(&f.board, grant, 4, 0, &target));
    const unsigned saves = f.save_count;
    request(&f, V2_STOP, NULL, 0);
    for (unsigned dt = 1; dt < 2000; ++dt) {
        healthy(&f, 10 + dt);
        if (dt % 200 == 0) receive(&f, SESSION_ID, f.request_seq, V2_STOP, NULL, 0);
        TEST_ASSERT_EACH_EQUAL_UINT8(100 - 5 * (dt / 100), f.physical.duty, 3);
        TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(saves, f.save_count);
        TEST_ASSERT_TRUE(f.board.stop_reply_pending);
    }
    healthy(&f, 2010);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EACH_EQUAL_UINT8(0, f.physical.duty, 3);
    TEST_ASSERT_EQUAL_UINT(saves + 1, f.save_count);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, f.flash.flags);
    ack(&f, V2_OK);
}

static void test_staggered_start_and_gradual_stop(void)
{
    fixture_t f;
    init(&f, true, &READY);
    f.simulate_startup = true;
    const uint32_t start = UINT32_MAX - 999;
    healthy(&f, start - 1);
    healthy(&f, start);
    for (unsigned dt = 200; dt <= 4400; dt += 200) {
        if (dt == 2000 || dt == 4000) {
            healthy(&f, start + dt - 1);
            TEST_ASSERT_EQUAL_UINT(dt == 2000 ? 1 : 5, f.physical.switches);
        }
        tach_step(&f, start + dt, 7, 7);
        TEST_ASSERT_EQUAL_UINT(dt < 2000 ? 1 : dt < 4000 ? 5 : 7, f.physical.switches);
    }
    TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, f.board.power.stage);
    const unsigned saves = f.save_count;
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_start(&f.board, false));
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, controller_v2_request_bootsel(&f.board));
    for (unsigned i = 1; i <= 7; ++i) {
        healthy(&f, start + 4400 + i * 100 - 1);
        TEST_ASSERT_EQUAL_UINT(40 - i * 5, f.physical.duty[0]);
        TEST_ASSERT_EQUAL_UINT(saves, f.save_count);
        healthy(&f, start + 4400 + i * 100);
        TEST_ASSERT_EQUAL_UINT(35 - i * 5, f.physical.duty[0]);
        TEST_ASSERT_EQUAL_UINT(f.physical.duty[0], f.physical.duty[1]);
        TEST_ASSERT_EQUAL_UINT(i < 4 ? 7 : i < 7 ? 3 : 0, f.physical.switches);
    }
    TEST_ASSERT_EQUAL_UINT(saves + 1, f.save_count);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, f.flash.flags);
}

static void test_power_sequence_and_vbus(void)
{
    fixture_t f;
    init(&f, true, NULL);
    f.simulate_startup = true;
    f.input.vbus_available = true;
    healthy(&f, 0);
    healthy(&f, 1);
    TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
    tach_step(&f, 201, 7, 7);
    healthy(&f, 401);
    TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
    tach_step(&f, 402, 7, 7);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
    for (unsigned ms = 602; ms <= 4402; ms += 200) tach_step(&f, ms, 7, 7);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, f.board.power.stage);
    f.input.flow = (v2_flow_t){.ml_min = 1400, .quality = V2_VALID, .seq = 1};
    f.input.vbus_high = true;
    open_session(&f, 4410);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f.board.status.output_state);
    healthy(&f, 4700);
    request(&f, V2_GET_POWER, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(V2_POWER, f.tx.kind);
    TEST_ASSERT_EQUAL_UINT(34, f.tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(7, f.tx_data[19]);
    uint8_t prepare[18] = {1, 42};
    append_u32(prepare + 9, 1);
    request(&f, V2_POWER_CONTROL, prepare, sizeof(prepare));
    ack(&f, V2_NO_PERMISSION);
    enable_writes(&f);
    request(&f, V2_POWER_CONTROL, prepare, sizeof(prepare));
    ack(&f, V2_OK);
    f.input.vbus_high = false;
    for (unsigned ms = 4800; ms < 7800; ms += 100) healthy(&f, ms);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    f.input.vbus_high = true;
    healthy(&f, 7800);
    TEST_ASSERT_EQUAL_UINT(POWER_PREPARED, f.board.power.state);
    TEST_ASSERT_EQUAL_UINT(3000, f.board.power.last_low_ms);
    f.input.vbus_high = false;
    controller_v2_link(&f.board, false);
    for (unsigned ms = 7900; ms <= 10900; ms += 100) healthy(&f, ms);
    TEST_ASSERT_TRUE(f.board.stopping);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    TEST_ASSERT_EQUAL_HEX64(0, f.flash.standby_id);
    finish_stop(&f);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EQUAL_HEX64(42, f.flash.standby_id);
    const v2_record_t saved = f.flash;
    TEST_ASSERT_EQUAL_HEX64(DEVICE_ID, saved.standby_device);
    for (unsigned changed = 0; changed < 3; ++changed) {
        v2_record_t other = saved;
        if (changed == 0) other.standby_device ^= 1;
        if (changed == 1) other.standby_build ^= 1;
        if (changed == 2) other.standby_build ^= 1u << 16;
        init(&f, true, &other);
        f.simulate_startup = true;
        f.input.vbus_available = f.input.vbus_high = true;
        healthy(&f, 1);
        healthy(&f, 201);
        healthy(&f, 203);
        TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_STOPPED, f.board.status.output_state);
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        TEST_ASSERT_EQUAL_HEX64(0, f.board.record.standby_id);
    }
    init(&f, true, &saved);
    f.simulate_startup = true;
    f.input.vbus_available = true;
    healthy(&f, 0);
    TEST_ASSERT_FALSE(f.board.launched);
    f.input.vbus_high = true;
    healthy(&f, 20);
    healthy(&f, 219);
    TEST_ASSERT_FALSE(f.board.launched);
    healthy(&f, 220);
    TEST_ASSERT_TRUE(f.board.launched);
    TEST_ASSERT_EQUAL_UINT(POWER_RESUMED, f.board.power.state);
    TEST_ASSERT_EQUAL_HEX64(0, f.flash.standby_id);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    healthy(&f, 500);
    TEST_ASSERT_FALSE(f.board.launched);
    TEST_ASSERT_EQUAL_HEX64(0, f.board.power.shutdown_id);
}

static uint32_t attempts;

static uint32_t count_attempts(bool begin)
{
    if (begin) return attempts++;
    attempts = 0;
    return 0;
}

static void test_interrupted_tests_are_bounded_and_known_stops_survive_migration(void)
{
    fixture_t f;
    v2_record_t saved = READY;
    saved.flags = V2_RECORD_UNCERTAIN;
    attempts = 0;
    for (unsigned trial = 0; trial < 4; ++trial) {
        init(&f, true, &saved);
        f.board.ops.start_attempts = count_attempts;
        f.simulate_startup = true;
        healthy(&f, 10);
        healthy(&f, 15);
        if (trial < 3) {
            TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_RUNNING, f.flash.flags);
        } else {
            TEST_ASSERT_EQUAL_UINT(STOP_RESET_LIMIT, f.board.power.stop_reason);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT, f.flash.flags);
            TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        }
        saved = f.flash;
    }
    const uint8_t flags[] = {V2_RECORD_STOPPED, V2_RECORD_OCP, V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST};
    for (size_t i = 0; i < sizeof(flags); ++i) {
        saved.flags = V2_RECORD_UNCERTAIN | flags[i];
        init(&f, true, &saved);
        f.simulate_startup = true;
        f.input.vbus_available = true;
        healthy(&f, 10);
        f.input.vbus_high = true;
        for (unsigned t = 100; t <= 5000; t += 100) healthy(&f, t);
        TEST_ASSERT_EQUAL_UINT(flags[i], f.board.record.flags);
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    }
}

static void test_vbus_timeout_and_manual_stop_during_standby(void)
{
    fixture_t f;
    init(&f, true, &READY);
    f.input.vbus_available = true;
    f.input.vbus_high = true;
    healthy(&f, 0);
    open_session(&f, 200);
    enable_writes(&f);
    uint8_t command[18] = {1, 9};
    append_u32(command + 9, READY.config.revision);
    request(&f, V2_POWER_CONTROL, command, sizeof(command));
    ack(&f, V2_OK);
    for (uint32_t t = 1200; t <= 120200; t += 1000) healthy(&f, t);
    TEST_ASSERT_EQUAL_UINT(POWER_EXPIRED, f.board.power.state);
    f.input.vbus_high = false;
    for (uint32_t t = 121200; t <= 125200; t += 1000) healthy(&f, t);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    TEST_ASSERT_TRUE(f.board.power.unexpected_loss);

    /* Create a real bound standby, not an unbound record already downgraded to STOPPED. */
    f.input.vbus_high = true;
    healthy(&f, 125300);
    healthy(&f, 125500);
    request(&f, V2_POWER_CONTROL, command, sizeof(command));
    ack(&f, V2_OK);
    f.input.vbus_high = false;
    for (unsigned t = 125600; t <= 128600; t += 100) healthy(&f, t);
    finish_stop(&f);
    TEST_ASSERT_EQUAL_HEX64(9, f.flash.standby_id);
    const v2_record_t standby = f.flash;
    init(&f, true, &standby);
    TEST_ASSERT_EQUAL_UINT(POWER_STANDBY, f.board.power.state);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    TEST_ASSERT_EQUAL_HEX64(0, f.flash.standby_id);
    f.input.vbus_available = true;
    f.input.vbus_high = true;
    healthy(&f, 10);
    healthy(&f, 800);
    TEST_ASSERT_FALSE(f.board.launched);
}

static void test_stop_does_not_extend_an_unconfirmed_motor_deadline(void)
{
    fixture_t f;
    init(&f, true, &READY);
    f.simulate_startup = true;
    for (unsigned ms = 0; ms <= 4000; ms += 200) tach_step(&f, ms, 1, 7);
    TEST_ASSERT_EQUAL_UINT(CHECK_FAN, f.board.power.stage);
    healthy(&f, 4199);
    TEST_ASSERT_EQUAL_UINT(V2_OK, controller_v2_stop(&f.board));
    TEST_ASSERT_EQUAL_UINT(5, f.physical.switches);
    tach_step(&f, 4200, 1, 7);
    TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(4, f.board.power.stalled);
    finish_stop(&f);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, f.flash.flags);
}

static void test_self_test_is_preempted_by_trip_monitor_loss_and_stop(void)
{
    fixture_t f;
    for (unsigned cause = 0; cause < 3; ++cause) {
        init(&f, true, &READY);
        f.simulate_startup = true;
        healthy(&f, 0);
        open_session(&f, 10);
        enable_writes(&f);
        TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
        uint8_t mode = V2_HOST_AUTO;
        request(&f, V2_ACQUIRE_CONTROL, &mode, 1);
        ack(&f, V2_STATE_BLOCKED);
        if (cause == 0) {
            f.input.current.raw_ma = 5100;
            sample_step(&f, 11);
            sample_step(&f, 13);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_OCP, f.flash.flags);
        } else if (cause == 1) {
            f.input.current.quality = V2_UNAVAILABLE;
            sample_step(&f, 1011);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST, f.flash.flags);
        } else {
            request(&f, V2_STOP, NULL, 0);
            finish_stop(&f);
            ack(&f, V2_OK);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_STOPPED, f.flash.flags);
        }
        healthy(&f, 2000);
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(CHECK_IDLE, f.board.power.stage);
    }
}

static void test_startup_isolates_bad_channels_even_during_forced_cooling(void)
{
    fixture_t f;
    v2_record_t interrupted = READY;
    interrupted.flags = V2_RECORD_RUNNING;
    init(&f, true, &interrupted);
    f.simulate_startup = true;
    f.input.vbus_available = true;
    f.input.vbus_high = true;
    healthy(&f, 0);
    f.input.vbus_high = false;
    for (unsigned t = 200; t <= 5800; t += 200) tach_step(&f, t, 2, 3);
    TEST_ASSERT_TRUE(f.board.power.unexpected_loss);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.stalled);
    TEST_ASSERT_EQUAL_UINT(4, f.board.power.invalid);
    TEST_ASSERT_EQUAL_UINT(2, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(40, f.physical.duty[1]);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    f.input.temperature[0] = (v2_temp_t){.quality = V2_VALID, .value = 6000, .seq = 1};
    healthy(&f, 5900);
    TEST_ASSERT_EQUAL_UINT(2, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(100, f.physical.duty[1]);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.duty[2]);

    init(&f, true, &READY);
    f.simulate_startup = true;
    for (unsigned t = 0; t <= 8200; t += 200) tach_step(&f, t, 0, 7);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT, f.flash.flags);
    TEST_ASSERT_EQUAL_UINT(STOP_NO_PUMP, f.board.power.stop_reason);
}

static void begin_checks(fixture_t *f, const v2_record_t *record)
{
    init(f, true, record);
    f->simulate_startup = true;
    f->input.vbus_available = true;
    f->input.vbus_high = true;
    healthy(f, 0);
    healthy(f, 1);
    TEST_ASSERT_EQUAL_UINT(1, f->physical.switches);
}

static void spin_sample(fixture_t *f, uint32_t ms, int32_t ma, uint8_t rotating, uint8_t valid)
{
    f->input.current.raw_ma = ma;
    f->input.current.ma = ma;
    f->input.current.quality = V2_VALID;
    f->input.rpm_window_ms = ms;
    f->input.rpm_valid = valid;
    for (unsigned i = 0; i < 3; ++i) f->input.rpm[i] = (rotating & (1u << i)) ? 1500 : 0;
    sample_step(f, ms);
}

static void test_startup_current_alone_confirms_each_channel_without_tach_updates(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    static const int32_t current[] = {450, 575, 625};
    static const int16_t delta[] = {100, 50, 125};
    static const unsigned stage[] = {CHECK_PUMP_A, CHECK_FAN, CHECK_PUMP_B, CHECK_FLOW};
    static const unsigned passed[] = {1, 5, 7};
    for (unsigned i = 0; i < 3; ++i) {
        const uint32_t start = 1 + 2000 * i;
        f.input.current.raw_ma = current[i];
        f.input.rpm_valid = 0;
        for (unsigned dt = 2; dt <= 400; dt += 2) {
            sample_step(&f, start + dt);
            if (dt < 400) TEST_ASSERT_EQUAL_UINT(stage[i], f.board.power.stage);
        }
        TEST_ASSERT_EQUAL_UINT(passed[i], f.board.power.passed);
        const unsigned channel = stage[i] - 1;
        TEST_ASSERT_EQUAL_INT16(delta[channel], f.board.power.delta_ma[channel]);
        if (i < 2) {
            sample_step(&f, start + 1000);
            sample_step(&f, start + 1999);
            TEST_ASSERT_EQUAL_UINT(stage[i], f.board.power.stage);
            sample_step(&f, start + 2000);
        }
        TEST_ASSERT_EQUAL_UINT(stage[i + 1], f.board.power.stage);
    }
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.invalid | f.board.power.stalled);
    TEST_ASSERT_EQUAL_UINT(0, f.input.rpm_valid);
    TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_CHECKING, f.board.status.output_state);
    f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = 2, .ml_min = 1450};
    sample_step(&f, 4402);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f.board.status.output_state);
    open_session(&f, 4420);
    request(&f, V2_GET_POWER, NULL, 0);
    TEST_ASSERT_EQUAL_UINT(34, f.tx.payload_len);
    TEST_ASSERT_EQUAL_UINT(7, f.tx_data[19]);
    for (unsigned i = 0; i < 3; ++i) {
        TEST_ASSERT_EQUAL_UINT(delta[i], f.tx_data[28 + 2 * i] | (f.tx_data[29 + 2 * i] << 8));
    }
}

static void test_startup_never_combines_partial_current_and_rpm_evidence(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    spin_sample(&f, 201, 450, 0, 7);
    spin_sample(&f, 401, 350, 1, 7);
    spin_sample(&f, 601, 450, 0, 7);
    spin_sample(&f, 801, 350, 1, 7);
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    spin_sample(&f, 1001, 350, 1, 7);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
    spin_sample(&f, 2001, 350, 1, 7);
    TEST_ASSERT_EQUAL_UINT(CHECK_FAN, f.board.power.stage);
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.delta_ma[0]);
    spin_sample(&f, 2201, 450, 1, 7);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
    spin_sample(&f, 2401, 450, 1, 7);
    TEST_ASSERT_EQUAL_UINT(5, f.board.power.passed);
    spin_sample(&f, 3201, 450, 1, 7);
    spin_sample(&f, 4001, 450, 1, 7);
    TEST_ASSERT_EQUAL_UINT(CHECK_PUMP_B, f.board.power.stage);
    spin_sample(&f, 4201, 450, 7, 7);
    spin_sample(&f, 4401, 450, 7, 7);
    TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, f.board.power.stage);
    TEST_ASSERT_EQUAL_UINT(7, f.board.power.passed);
}

static void test_startup_current_needs_fresh_consecutive_windows_and_a_clean_baseline(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    spin_sample(&f, 201, 450, 0, 0);
    controller_v2_step(&f.board, 401, &f.input); /* Same INA219 conversion. */
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    spin_sample(&f, 601, 450, 0, 0); /* Missing window breaks continuity. */
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    f.input.current.quality = V2_UNAVAILABLE;
    sample_step(&f, 603);
    spin_sample(&f, 801, 450, 0, 0);
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    spin_sample(&f, 1001, 360, 0, 0);
    spin_sample(&f, 1201, 360, 0, 0);
    spin_sample(&f, 1401, 250, 0, 0);
    spin_sample(&f, 1601, 250, 0, 0);
    spin_sample(&f, 1801, 2000, 0, 0);
    spin_sample(&f, 2001, 2000, 0, 0);
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    spin_sample(&f, 2201, 450, 0, 0);
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    spin_sample(&f, 2401, 450, 0, 0);
    TEST_ASSERT_EQUAL_UINT(CHECK_FAN, f.board.power.stage);
    /* Pump A changes to 100%. Its extra draw cannot confirm the fan. */
    f.input.temperature[0] = (v2_temp_t){.quality = V2_VALID, .seq = 1, .value = 6200};
    spin_sample(&f, 2410, 450, 0, 0);
    spin_sample(&f, 2610, 600, 0, 0);
    spin_sample(&f, 2810, 600, 0, 0);
    TEST_ASSERT_EQUAL_UINT(CHECK_FAN, f.board.power.stage);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
    spin_sample(&f, 3410, 600, 4, 7);
    spin_sample(&f, 3610, 600, 4, 7);
    TEST_ASSERT_EQUAL_UINT(5, f.board.power.passed);
    spin_sample(&f, 4401, 600, 4, 7);
    TEST_ASSERT_EQUAL_UINT(CHECK_PUMP_B, f.board.power.stage);
}

static void test_spin_current_checks_fractional_mean_before_rounding(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned dt = 2; dt <= 400; dt += 2) {
        spin_sample(&f, 1 + dt, dt % 200 ? 851 : 850, 0, 7);
    }
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    spin_sample(&f, 601, 850, 0, 7);
    spin_sample(&f, 801, 850, 0, 7);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
    spin_sample(&f, 1601, 850, 0, 7);
    spin_sample(&f, 2001, 850, 0, 7);
    for (unsigned dt = 2; dt <= 400; dt += 2) {
        spin_sample(&f, 2001 + dt, dt % 200 ? 1151 : 1150, 0, 7);
    }
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
    spin_sample(&f, 2601, 1150, 0, 7);
    spin_sample(&f, 2801, 1150, 0, 7);
    TEST_ASSERT_EQUAL_UINT(5, f.board.power.passed);
    spin_sample(&f, 3601, 1150, 0, 7);
    spin_sample(&f, 4001, 1150, 0, 7);
    spin_sample(&f, 4201, 1180, 0, 7);
    spin_sample(&f, 4401, 1180, 0, 7);
    TEST_ASSERT_EQUAL_UINT(7, f.board.power.passed);
}

static void test_isolation_remeasures_a_contaminated_baseline_before_pump_b_start(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned ms = 201; ms <= 4001; ms += 200) {
        /* Forced cooling changes A's draw while the fan is being checked. */
        if (ms == 2201) f.input.temperature[0] = (v2_temp_t){6200, V2_VALID, 0, 1};
        spin_sample(&f, ms, ms <= 2001 ? 450 : 600, 1, 7);
    }
    TEST_ASSERT_EQUAL_UINT(4, f.board.power.stalled);
    TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
    controller_v2_step(&f.board, 4002, &f.input);
    TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
    spin_sample(&f, 4003, 475, 1, 7);
    TEST_ASSERT_EQUAL_UINT(3, f.physical.switches);
    spin_sample(&f, 4203, 575, 1, 7);
    spin_sample(&f, 4403, 575, 1, 7);
    TEST_ASSERT_EQUAL_UINT(100, f.board.power.delta_ma[1]);
    TEST_ASSERT_EQUAL_UINT(3, f.board.power.passed);
    TEST_ASSERT_EQUAL_UINT(3, f.physical.switches);
}

static void test_isolation_uses_latest_tach_quality_even_at_first_overlimit(void)
{
    for (unsigned valid = 0; valid <= 1; ++valid) {
        fixture_t f;
        begin_checks(&f, &READY);
        for (unsigned t = 201; t < 2001; t += 200) tach_step(&f, t, 0, !valid);
        spin_sample(&f, 2001, 5100, 1, valid);
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(valid, f.board.power.stalled);
        TEST_ASSERT_EQUAL_UINT(!valid, f.board.power.invalid);
        TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    }
}

static void test_prestart_flow_filter_preserves_unavailable_quality(void)
{
    fixture_t f;
    init(&f, true, &READY);
    f.simulate_startup = true;
    f.input.flow = (v2_flow_t){.quality = V2_UNAVAILABLE, .seq = 2};
    healthy(&f, 0);
    healthy(&f, 2);
    healthy(&f, 4);
    TEST_ASSERT_EQUAL_UINT(V2_UNAVAILABLE, f.board.inputs.flow.quality);
    f.input.flow.quality = V2_VALID;
    f.input.flow.ml_min = 1500;
    healthy(&f, 6);
    TEST_ASSERT_EQUAL_UINT(V2_EXPIRED, f.board.inputs.flow.quality);
}

static void test_startup_delta_bounds_transients_and_fan_deadline(void)
{
    for (unsigned late = 0; late < 2; ++late) {
        fixture_t f;
        begin_checks(&f, &READY);
        /* An impulse before the boundary and another at the boundary do
         * not establish a sustained increase, even in adjacent windows. */
        for (unsigned dt = 2; dt <= 400; dt += 2) {
            const int32_t ma = dt < 200 || dt == 400 ? 450 : 350;
            spin_sample(&f, 1 + dt, ma, 0, 7);
        }
        TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
        TEST_ASSERT_EQUAL_UINT(1, f.board.power.delta_ma[0]);
        spin_sample(&f, 601, 379, 0, 7);
        spin_sample(&f, 801, 379, 0, 7);
        spin_sample(&f, 1001, 380, 0, 7);
        TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
        spin_sample(&f, 1201, 380, 0, 7);
        TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
        spin_sample(&f, 2001, 380, 0, 7);
        TEST_ASSERT_EQUAL_UINT(CHECK_FAN, f.board.power.stage);
        for (unsigned t = 2201; t <= 3601; t += 200) {
            spin_sample(&f, t, t < 3001 ? 399 : 681, 0, 7);
        }
        spin_sample(&f, 3801, 400, 0, 7);
        TEST_ASSERT_EQUAL_UINT(1, f.board.power.passed);
        spin_sample(&f, 4001 + late, 400, 0, 7);
        TEST_ASSERT_EQUAL_UINT(CHECK_PUMP_B, f.board.power.stage);
        const unsigned baseline = late ? 380 : 400;
        spin_sample(&f, 4201 + late, baseline + 501, 0, 7);
        spin_sample(&f, 4401 + late, baseline + 501, 0, 7);
        spin_sample(&f, 4601 + late, baseline + 500, 0, 7);
        TEST_ASSERT_EQUAL_UINT(CHECK_PUMP_B, f.board.power.stage);
        spin_sample(&f, 4801 + late, baseline + 500, 0, 7);
        TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, f.board.power.stage);
        TEST_ASSERT_EQUAL_UINT(late ? 3 : 7, f.board.power.passed);
        TEST_ASSERT_EQUAL_UINT(late ? 4 : 0, f.board.power.stalled);
    }
}

static void test_isolated_pump_draw_does_not_mask_the_next_current_step(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned t = 201; t <= 3001; t += 200) spin_sample(&f, t, 1000, 0, 7);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.stalled);
    TEST_ASSERT_EQUAL_UINT(4, f.physical.switches);
    spin_sample(&f, 3201, 450, 0, 0);
    spin_sample(&f, 3401, 450, 0, 0);
    TEST_ASSERT_EQUAL_UINT(100, f.board.power.delta_ma[2]);
    TEST_ASSERT_EQUAL_UINT(CHECK_FAN, f.board.power.stage);
    for (unsigned t = 3601; t <= 5001; t += 200) spin_sample(&f, t, 450, 0, 0);
    spin_sample(&f, 5201, 500, 0, 0);
    spin_sample(&f, 5401, 500, 0, 0);
    TEST_ASSERT_EQUAL_UINT(6, f.board.power.passed);
    spin_sample(&f, 5402, 500, 0, 0);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    TEST_ASSERT_EQUAL_UINT(6, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(40, f.physical.duty[1]);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, v2_acquire(&f.board, V2_HOST_AUTO));
}

static void test_current_only_startup_obeys_deadlines_wrap_and_trip(void)
{
    const uint32_t start = UINT32_MAX - 2999u;
    for (unsigned late = 0; late < 2; ++late) {
        fixture_t f;
        init(&f, true, &READY);
        f.simulate_startup = true;
        healthy(&f, start - 1);
        healthy(&f, start);
        for (unsigned t = 200; t <= 2600; t += 200) spin_sample(&f, start + t, 350, 0, 7);
        spin_sample(&f, start + 2800, 450, 0, 7);
        spin_sample(&f, start + 3000 + late, 450, 0, 7);
        TEST_ASSERT_EQUAL_UINT(late ? 0 : 1, f.board.power.passed);
        TEST_ASSERT_EQUAL_UINT(late ? 1 : 0, f.board.power.stalled);
    }
    fixture_t f;
    begin_checks(&f, &READY);
    spin_sample(&f, 201, 450, 1, 7);
    spin_sample(&f, 401, 5100, 1, 7);
    TEST_ASSERT_EQUAL_UINT(0, f.board.power.passed);
    spin_sample(&f, 403, 5100, 1, 7);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_OCP, f.board.status.output_state);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
}

static void test_preparation_preserves_flow_loss_after_closed_loop(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned t = 201; t <= 4801; t += 200) {
        f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = t, .ml_min = 1500};
        tach_step(&f, t, 7, 7);
    }
    f.input.flow.quality = V2_UNAVAILABLE;
    healthy(&f, 4900);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    TEST_ASSERT_EQUAL_UINT(V2_OK, v2_power_control(&f.board, 1, 42, READY.config.revision, V2_BOARD_AUTO, 0));
    healthy(&f, 4901);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    TEST_ASSERT_EQUAL_UINT(40, f.physical.duty[0]);
    TEST_ASSERT_EQUAL_UINT(V2_LOOP_FALLBACK, f.board.status.pump_loop);
}

static void test_vbus_low_must_qualify_before_prepare_expires(void)
{
    for (uint32_t edge = 116999; edge <= 117001; ++edge) {
        fixture_t f;
        init(&f, true, &READY);
        f.input.vbus_available = f.input.vbus_high = true;
        const uint32_t start = UINT32_MAX - 60000u;
        healthy(&f, start - 201);
        healthy(&f, start);
        TEST_ASSERT_EQUAL_UINT(V2_OK, v2_power_control(&f.board, 1, 42, READY.config.revision, V2_BOARD_AUTO, 0));
        for (unsigned t = 1000; t <= 116000; t += 1000) healthy(&f, start + t);
        healthy(&f, start + 116900);
        f.input.vbus_high = false;
        for (unsigned t = edge; t <= 119998; t += 500) healthy(&f, start + t);
        healthy(&f, start + 119998);
        TEST_ASSERT_EQUAL_UINT(7, f.physical.switches);
        healthy(&f, start + 120002);
        TEST_ASSERT_EQUAL_UINT(edge < 117000, f.board.stopping);
        if (edge < 117000) finish_stop(&f);
        TEST_ASSERT_EQUAL_UINT(edge < 117000 ? POWER_STANDBY : POWER_EXPIRED, f.board.power.state);
        TEST_ASSERT_EQUAL_UINT(edge < 117000 ? 0 : 7, f.physical.switches);
    }
}

static void test_slow_pumps_have_independent_deadlines_but_fan_keeps_two_seconds(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned pump = 0; pump < 2; ++pump) {
        const unsigned start = 1 + pump * 5000;
        const unsigned enabled = pump == 0 ? 1 : 3;
        for (unsigned elapsed = 200; elapsed <= 2800; elapsed += 200) {
            tach_step(&f, start + elapsed, elapsed == 2800 ? enabled : pump, 7);
            TEST_ASSERT_EQUAL_UINT(CHECK_PUMP_A + pump, f.board.power.stage);
            TEST_ASSERT_EQUAL_UINT(enabled, f.physical.switches);
        }
        tach_step(&f, start + 3000, enabled, 7);
        TEST_ASSERT_EQUAL_UINT(enabled, f.board.power.passed);
        if (!pump) {
            TEST_ASSERT_EQUAL_UINT(CHECK_FAN, f.board.power.stage);
            for (unsigned t = 3201; t < 5001; t += 200) tach_step(&f, t, 1, 7);
            TEST_ASSERT_EQUAL_UINT(5, f.physical.switches);
            tach_step(&f, 5001, 1, 7);
            TEST_ASSERT_EQUAL_UINT(CHECK_PUMP_B, f.board.power.stage);
        }
    }
    TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, f.board.power.stage);
    TEST_ASSERT_EQUAL_UINT(4, f.board.power.stalled);
    TEST_ASSERT_EQUAL_UINT(3, f.physical.switches);
}

static void test_slow_pumps_respect_flow_deadline_and_cooling_exit(void)
{
    for (unsigned hot = 0; hot < 2; ++hot) {
        fixture_t f;
        begin_checks(&f, &READY);
        if (hot) {
            f.input.temperature[0] = (v2_temp_t){.seq = 1, .quality = V2_VALID, .value = 6200};
            f.input.temperature[1] = (v2_temp_t){.seq = 1, .quality = V2_VALID, .value = 3000};
            healthy(&f, 2);
            f.input.temperature[0].value = 3000;
            healthy(&f, 101);
        }
        /* A passes at 2600 ms, fan at 3000 ms, B starts at 4600 ms. */
        for (unsigned t = 201; t <= 5001; t += 200) {
            const unsigned rotating = t < 2401 ? 0 : t < 5001 ? 5 : 7;
            tach_step(&f, t, rotating, 7);
        }
        TEST_ASSERT_EQUAL_UINT(CHECK_PUMP_B, f.board.power.stage);
        TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
        TEST_ASSERT_EQUAL_UINT(hot ? 100 : 40, f.physical.duty[0]);
        TEST_ASSERT_EQUAL_UINT(hot ? 100 : 35, f.physical.duty[1]);
        healthy(&f, 5101);
        TEST_ASSERT_FALSE(f.board.cooling);
        tach_step(&f, 5201, 7, 7);
        TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, f.board.power.stage);
        TEST_ASSERT_EQUAL_UINT(hot ? 95 : 40, f.physical.duty[0]);
        TEST_ASSERT_EQUAL_UINT(hot ? 95 : 40, f.physical.duty[1]);
        healthy(&f, 5300);
        TEST_ASSERT_EQUAL_UINT(hot ? 95 : 40, f.physical.duty[0]);
        healthy(&f, 5301);
        TEST_ASSERT_EQUAL_UINT(hot ? 90 : 40, f.physical.duty[0]);
    }
}

static void test_late_or_unsafe_pump_does_not_get_another_window(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned t = 201; t <= 2601; t += 200) tach_step(&f, t, 0, 7);
    tach_step(&f, 2801, 1, 7);
    tach_step(&f, 3002, 1, 7);
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.stalled);
    TEST_ASSERT_EQUAL_UINT(4, f.physical.switches);

    begin_checks(&f, &READY);
    for (unsigned t = 201; t <= 2201; t += 200) tach_step(&f, t, 0, 7);
    f.input.current.raw_ma = 5100;
    sample_step(&f, 2203);
    TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
    sample_step(&f, 2205);
    TEST_ASSERT_EQUAL_UINT(V2_RECORD_OCP, f.flash.flags);
}

static void test_current_gaps_cannot_extend_channel_deadline(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned ms = 3; ms <= 6001; ms += 2) {
        f.input.current.quality = ms % 4 == 3 ? V2_VALID : V2_UNAVAILABLE;
        f.input.current.raw_ma = 5100;
        sample_step(&f, ms);
        TEST_ASSERT_EQUAL_UINT(ms < 2001 ? 1 : 0, f.physical.switches);
    }
    TEST_ASSERT_EQUAL_UINT(1, f.board.power.invalid);
    healthy(&f, 6003);
    TEST_ASSERT_EQUAL_UINT(4, f.physical.switches);
}

static void test_hot_isolation_requires_post_fault_safe_current(void)
{
    for (unsigned scenario = 0; scenario < 3; ++scenario) {
        fixture_t f;
        begin_checks(&f, &READY);
        for (unsigned t = 201; t <= 3801; t += 200) tach_step(&f, t, 1, 7);
        f.input.current.raw_ma = 5100;
        f.input.temperature[0] = (v2_temp_t){.value = 6200, .seq = 1, .quality = V2_VALID};
        sample_step(&f, 4001);
        TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[0]);
        TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_FORCE_COOLING);
        if (!scenario) {
            healthy(&f, 4003);
            TEST_ASSERT_EQUAL_UINT(3, f.physical.switches);
            TEST_ASSERT_EQUAL_UINT(100, f.physical.duty[0]);
        } else if (scenario == 1) {
            sample_step(&f, 4003);
            TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
            TEST_ASSERT_TRUE(f.flash.flags & V2_RECORD_OCP);
        } else {
            for (unsigned dt = 2; dt <= V2_CURRENT_MAX_AGE_MS + 2; dt += 2) {
                f.input.current.quality = dt % 4 ? V2_UNAVAILABLE : V2_VALID;
                sample_step(&f, 4001 + dt);
                TEST_ASSERT_TRUE(f.physical.duty[0] <= 35);
            }
            TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
            TEST_ASSERT_TRUE(f.flash.flags & V2_RECORD_CURRENT_LOST);
        }
    }
}

static void alternating_hot_current(fixture_t *f, uint32_t start, unsigned duration)
{
    f->input.temperature[0] = (v2_temp_t){.value = 6200, .seq = 1, .quality = V2_VALID};
    f->input.current.raw_ma = 5100;
    for (unsigned dt = 0; dt < duration; dt += 2) {
        if (dt % 4 == 0) {
            f->input.current.quality = V2_VALID;
            sample_step(f, start + dt);
        } else {
            f->input.current.quality = V2_UNAVAILABLE;
            f->input.current.age_ms = 2;
            controller_v2_step(&f->board, start + dt, &f->input);
        }
    }
}

static void test_hot_isolation_checks_timeout_before_accepting_safe_current(void)
{
    for (unsigned gap = 1000; gap <= 1002; gap += 2) {
        fixture_t f;
        begin_checks(&f, &READY);
        for (unsigned t = 201; t <= 3801; t += 200) tach_step(&f, t, 1, 7);
        alternating_hot_current(&f, 4001, gap);
        TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
        TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[0]);
        healthy(&f, 4001 + gap);
        if (gap == 1000) {
            TEST_ASSERT_EQUAL_UINT(3, f.physical.switches);
            TEST_ASSERT_EQUAL_UINT(100, f.physical.duty[0]);
            TEST_ASSERT_EQUAL_UINT(100, f.physical.duty[1]);
        } else {
            TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST, f.flash.flags);
            TEST_ASSERT_EQUAL_UINT(STOP_CURRENT_LOST, f.board.power.stop_reason);
            healthy(&f, 5005);
            TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
            TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        }
    }
}

static void test_hot_post_flash_wait_requires_new_safe_current_within_one_second(void)
{
    const uint32_t start = UINT32_MAX - 500u;
    for (unsigned late = 0; late < 2; ++late) {
        fixture_t f;
        init(&f, true, &READY);
        f.simulate_startup = true;
        healthy(&f, start - 2u);
        TEST_ASSERT_EQUAL_UINT(V2_RECORD_RUNNING, f.flash.flags);
        alternating_hot_current(&f, start, 1000);
        TEST_ASSERT_TRUE(f.board.waiting_first_sample);
        TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        if (!late) {
            healthy(&f, start + 1000);
            TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
            TEST_ASSERT_EQUAL_UINT(100, f.physical.duty[0]);
        } else {
            alternating_hot_current(&f, start + 1000, 1002);
            TEST_ASSERT_EQUAL_UINT(V2_RECORD_WAIT | V2_RECORD_CURRENT_LOST, f.flash.flags);
            TEST_ASSERT_FALSE(f.board.waiting_first_sample);
            healthy(&f, start + 2002);
            TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_WAITING, f.board.status.output_state);
            TEST_ASSERT_EQUAL_UINT(0, f.physical.switches);
        }
    }
}

static void test_hot_start_overrides_duties_during_spin_and_flow_wait(void)
{
    for (unsigned hot = 4026; hot <= 4426; hot += 400) {
        fixture_t f;
        begin_checks(&f, &READY);
        for (unsigned t = 201; t < hot; t += 200) tach_step(&f, t, 7, 7);
        TEST_ASSERT_EQUAL_UINT(hot == 4026 ? CHECK_PUMP_B : CHECK_FLOW, f.board.power.stage);
        f.input.temperature[0] = (v2_temp_t){.quality = V2_VALID, .value = 6200, .seq = 1};
        healthy(&f, hot);
        TEST_ASSERT_EACH_EQUAL_UINT8(100, f.physical.duty, 3);
    }
    fixture_t f;
    begin_checks(&f, &READY);
    f.input.temperature[0] = (v2_temp_t){.quality = V2_VALID, .value = 6200, .seq = 1};
    healthy(&f, 10);
    TEST_ASSERT_EQUAL_UINT(1, f.physical.switches);
    TEST_ASSERT_EQUAL_UINT(100, f.physical.duty[0]);
}

static void test_flow_requires_post_enable_pulses_and_blocks_degraded_auto(void)
{
    fixture_t f;
    begin_checks(&f, &READY);
    for (unsigned t = 201; t <= 4401; t += 200) {
        f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = 2, .ml_min = 90, .age_ms = t + 10};
        tach_step(&f, t, 7, 7);
    }
    f.input.flow.age_ms = 4510;
    healthy(&f, 4500);
    TEST_ASSERT_EQUAL_UINT(CHECK_FLOW, f.board.power.stage);
    f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = 3, .ml_min = 1500};
    healthy(&f, 4600);
    ++f.input.flow.seq;
    healthy(&f, 4800);
    TEST_ASSERT_EQUAL_UINT(V2_OUTPUT_RUNNING, f.board.status.output_state);
    f.input.flow.quality = V2_UNAVAILABLE;
    healthy(&f, 4900);
    TEST_ASSERT_TRUE(f.board.status.flags & V2_FLAG_NO_FLOW);
    TEST_ASSERT_EQUAL_UINT(V2_STATE_BLOCKED, v2_acquire(&f.board, V2_HOST_AUTO));
    f.input.flow.quality = V2_VALID;
    ++f.input.flow.seq;
    healthy(&f, 5000);
    TEST_ASSERT_EQUAL_UINT(V2_OK, v2_acquire(&f.board, V2_HOST_AUTO));
}

static void test_tach_overflow_and_saved_spin_floor(void)
{
    uint16_t rpm;
    TEST_ASSERT_FALSE(tach_rpm(437, 200, &rpm));
    TEST_ASSERT_EQUAL_UINT(0, rpm);
    TEST_ASSERT_FALSE(tach_rpm(1, 0, &rpm));
    TEST_ASSERT_TRUE(tach_rpm(20, 200, &rpm));
    TEST_ASSERT_EQUAL_UINT(3000, rpm);
    fixture_t f;
    init(&f, true, &READY);
    v2_record_t saved = READY;
    saved.tuning = *v2_saved_tuning(&f.board);
    saved.tuning_saved = true;
    saved.tuning.minimum[1] = 35;
    begin_checks(&f, &saved);
    for (unsigned t = 201; t <= 2001; t += 200) tach_step(&f, t, 7, 7);
    TEST_ASSERT_EQUAL_UINT(35, f.physical.duty[2]);
}

static void test_warm_cancel_requires_matching_id_even_when_degraded(void)
{
    for (unsigned id = 42; id <= 43; ++id) {
        fixture_t f;
        begin_checks(&f, &READY);
        for (unsigned t = 201; t <= 7401; t += 200) {
            f.input.flow = (v2_flow_t){.quality = V2_VALID, .seq = t, .ml_min = 1500};
            tach_step(&f, t, 5, 7);
        }
        TEST_ASSERT_EQUAL_UINT(2, f.board.power.stalled);
        TEST_ASSERT_EQUAL_UINT(V2_OK, v2_power_control(&f.board, 1, 42, 4, 0, 0));
        TEST_ASSERT_EQUAL_UINT(id == 42 ? V2_OK : V2_STATE_BLOCKED,
                               v2_power_control(&f.board, 0, id, 4, 0, 0));
        f.input.vbus_high = false;
        for (unsigned t = 7500; t <= 10500; t += 100) healthy(&f, t);
        if (id != 42) finish_stop(&f);
        TEST_ASSERT_EQUAL_UINT(id == 42 ? 5 : 0, f.physical.switches);
    }
}

int main(void)
{
    UNITY_BEGIN();
    RUN_TEST(test_full_duty_stop_takes_two_seconds_before_ack);
    RUN_TEST(test_staggered_start_and_gradual_stop);
    RUN_TEST(test_stop_keeps_protection_active_and_survives_disconnect);
    RUN_TEST(test_startup_current_alone_confirms_each_channel_without_tach_updates);
    RUN_TEST(test_startup_never_combines_partial_current_and_rpm_evidence);
    RUN_TEST(test_startup_current_needs_fresh_consecutive_windows_and_a_clean_baseline);
    RUN_TEST(test_spin_current_checks_fractional_mean_before_rounding);
    RUN_TEST(test_isolation_remeasures_a_contaminated_baseline_before_pump_b_start);
    RUN_TEST(test_isolation_uses_latest_tach_quality_even_at_first_overlimit);
    RUN_TEST(test_prestart_flow_filter_preserves_unavailable_quality);
    RUN_TEST(test_startup_delta_bounds_transients_and_fan_deadline);
    RUN_TEST(test_isolated_pump_draw_does_not_mask_the_next_current_step);
    RUN_TEST(test_current_only_startup_obeys_deadlines_wrap_and_trip);
    RUN_TEST(test_preparation_preserves_flow_loss_after_closed_loop);
    RUN_TEST(test_vbus_low_must_qualify_before_prepare_expires);
    RUN_TEST(test_slow_pumps_have_independent_deadlines_but_fan_keeps_two_seconds);
    RUN_TEST(test_slow_pumps_respect_flow_deadline_and_cooling_exit);
    RUN_TEST(test_late_or_unsafe_pump_does_not_get_another_window);
    RUN_TEST(test_current_gaps_cannot_extend_channel_deadline);
    RUN_TEST(test_hot_isolation_requires_post_fault_safe_current);
    RUN_TEST(test_hot_isolation_checks_timeout_before_accepting_safe_current);
    RUN_TEST(test_hot_post_flash_wait_requires_new_safe_current_within_one_second);
    RUN_TEST(test_hot_start_overrides_duties_during_spin_and_flow_wait);
    RUN_TEST(test_flow_requires_post_enable_pulses_and_blocks_degraded_auto);
    RUN_TEST(test_tach_overflow_and_saved_spin_floor);
    RUN_TEST(test_warm_cancel_requires_matching_id_even_when_degraded);
    RUN_TEST(test_power_sequence_and_vbus);
    RUN_TEST(test_interrupted_tests_are_bounded_and_known_stops_survive_migration);
    RUN_TEST(test_vbus_timeout_and_manual_stop_during_standby);
    RUN_TEST(test_stop_does_not_extend_an_unconfirmed_motor_deadline);
    RUN_TEST(test_self_test_is_preempted_by_trip_monitor_loss_and_stop);
    RUN_TEST(test_startup_isolates_bad_channels_even_during_forced_cooling);
    RUN_TEST(test_open_read_only_and_reconnect);
    RUN_TEST(test_bootsel_refuses_a_stop_that_failed_to_persist);
    RUN_TEST(test_bootsel_preserves_overcurrent_latched_at_a_persisted_stop);
    RUN_TEST(test_protection_requests_replay_once_and_never_reuse_lease);
    RUN_TEST(test_host_auto_uses_fresh_transmitted_references_and_panel_can_take_over);
    RUN_TEST(test_host_auto_rejects_telemetry_captured_before_config_change);
    RUN_TEST(test_host_auto_loop_status_follows_the_applied_target_for_each_loop);
    RUN_TEST(test_manual_zero_ramps_until_the_switch_is_opened);
    RUN_TEST(test_local_duty_keeps_the_other_actuator_switches);
    RUN_TEST(test_commissioning_save_failure_and_restart);
    RUN_TEST(test_overcurrent_uses_signed_magnitude_for_trip_clear_and_start);
    RUN_TEST(test_overcurrent_restarts_after_unavailable_sample);
    RUN_TEST(test_overcurrent_restarts_after_expired_sample_while_waiting);
    RUN_TEST(test_overcurrent_checks_interval_between_samples_across_timer_wrap);
    RUN_TEST(test_current_gap_is_checked_before_accepting_a_recovered_sample);
    RUN_TEST(test_current_gap_uses_sample_time_and_restarts_overcurrent_count);
    RUN_TEST(test_overcurrent_loss_and_recovery_require_explicit_start);
    RUN_TEST(test_independent_loops_ambient_recovery_and_protection_precedence);
    RUN_TEST(test_cooling_exit_decreases_duty_gradually_in_all_modes);
    RUN_TEST(test_cooling_exit_limits_a_delayed_host_auto_target);
    RUN_TEST(test_cooling_exit_preserves_immediate_off_requests);
    RUN_TEST(test_shared_profile_vectors_cover_capped_integration_saturation_and_reentry);
    RUN_TEST(test_provisional_profile_interlock_and_timer_wrap);
    RUN_TEST(test_no_flow_fallback_survives_a_full_uptime_wrap_until_restart);
    RUN_TEST(test_cup_calibration_saves_both_curves_once_and_keeps_failure_atomic);
    RUN_TEST(test_cup_calibration_rejects_noisy_fit_and_ends_with_the_session);
    RUN_TEST(test_cup_calibration_drops_fast_cooling_and_counts_only_usable_bins);
    RUN_TEST(test_tuning_is_reversible_session_scoped_and_saves_only_stopped);
    RUN_TEST(test_default_flow_window_checks_new_writes_but_loads_legacy_records);
    RUN_TEST(test_forced_cooling_cancels_trial_on_the_first_hot_sample);
    RUN_TEST(test_fan_restart_exhausts_attempts_and_protection_cuts_the_fault_duty);
    RUN_TEST(test_trial_changes_and_rollback_preserve_fan_retry_budget_and_fault);
    RUN_TEST(test_fan_restart_returns_from_applied_duty_at_the_configured_rate);
    RUN_TEST(test_fan_leaves_fault_duty_smoothly_without_temperature_feedback);
    RUN_TEST(test_fan_calibration_measures_repeated_starts_and_never_writes_flash);
    return UNITY_END();
}
