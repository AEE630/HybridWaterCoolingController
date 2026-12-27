#include "v2_storage.h"
#ifndef V2_FLASH_SIMULATION
#include "boards/pico_v1backport.h"
#include "hw_actuators.h"

#include <hardware/flash.h>
#include <hardware/regs/addressmap.h>
#include <hardware/sync.h>
#include <hardware/watchdog.h>
#include <hardware/structs/watchdog.h>
#include <string.h>

extern uint8_t _FS_start[];
extern uint8_t _FS_end[];
extern uint8_t _EEPROM_start[];
extern uint8_t __flash_binary_end[];

_Static_assert(FLASH_PAGE_SIZE == V2_STORAGE_PAGE_SIZE, "v2 slots use native pages");
_Static_assert(FLASH_SECTOR_SIZE == V2_STORAGE_SECTOR_SIZE, "v2 slots use native sectors");
_Static_assert(V2_FLASH_REGION_BYTES >= 2u * V2_STORAGE_SECTOR_SIZE, "v2 flash journal needs two sectors");

#endif
_Static_assert(sizeof(v2_slot_pages_t) <= FLASH_SECTOR_SIZE, "intent fits slot");
#define STOP_SCRATCH 0x53545000u
#define STOP_FLAGS (V2_RECORD_STOPPED | V2_RECORD_OCP | V2_RECORD_WAIT)
static int active_slot = -1;
static uint32_t generation;

#ifndef V2_FLASH_SIMULATION
static bool region_valid(void)
{
    const uintptr_t start = (uintptr_t)_FS_start;
    const uintptr_t end = (uintptr_t)_FS_end;
    return start >= XIP_BASE && end > start && end - start == V2_FLASH_REGION_BYTES &&
        start % FLASH_SECTOR_SIZE == 0 && end % FLASH_SECTOR_SIZE == 0 &&
        (uintptr_t)__flash_binary_end <= start && end == (uintptr_t)_EEPROM_start &&
        end <= XIP_BASE + V2_BOARD_FLASH_BYTES - FLASH_SECTOR_SIZE;
}

static const v2_slot_pages_t *slot_pages(unsigned slot)
{
    return (const v2_slot_pages_t *)((uintptr_t)_FS_start + slot * FLASH_SECTOR_SIZE);
}

static bool outputs_off(void)
{
    uint8_t a, b, fan;
    hw_actuators_get_duties(&a, &b, &fan);
    return !a && !b && !fan && hw_actuators_get_switches() == 0;
}

#endif

static bool write_stop_marker(uint8_t flags)
{
    const v2_slot_pages_t *active = slot_pages((unsigned)active_slot);
    const uint8_t *page = active->stop;
    if (v2_stop_pending(page)) {
        if (!(flags & V2_RECORD_OCP) || (page[0] & V2_RECORD_OCP)) return true;
        page = active->trip;
        if (v2_stop_pending(page)) return true;
    }

    uint8_t marker[FLASH_PAGE_SIZE];
    v2_stop_page(marker, flags);
    const uint32_t saved = save_and_disable_interrupts();
    flash_range_program((uint32_t)((uintptr_t)page - XIP_BASE), marker, FLASH_PAGE_SIZE);
    restore_interrupts(saved);
    return memcmp(page, marker, sizeof(marker)) == 0;
}

v2_storage_load_t v2_storage_load(v2_record_t *record)
{
    if (!region_valid()) {
        return V2_STORAGE_INVALID_LAYOUT;
    }
    v2_slot_record_t selected;
    const v2_storage_load_t load = v2_slot_select(&selected, &active_slot, slot_pages(0), slot_pages(1));
    generation = selected.generation;
    *record = selected.record;
    const uint32_t intent = watchdog_hw->scratch[1];
    if ((intent & ~255u) == STOP_SCRATCH) {
        const uint8_t flags = (uint8_t)intent;
        const bool already_saved = !record->standby_id && (record->flags & STOP_FLAGS) &&
            (record->flags & flags) == flags;
        v2_recover_stop(record, flags);
        /* Scratch cannot survive a power cut. Only append to the trusted slot,
         * before setup enables the watchdog and the controller can start. */
        if (active_slot >= 0 && !already_saved && outputs_off()) {
            (void)write_stop_marker(record->flags);
        }
        /* Keep scratch and report the fault until a full commit, even with blank slots. */
        return V2_STORAGE_RECOVERED;
    }
    return load;
}

enum { NORMAL_WATCHDOG_MS = 50u, FLASH_WATCHDOG_MS = 1500u };

void v2_storage_mark_stop(uint8_t flags)
{
    watchdog_hw->scratch[1] = STOP_SCRATCH | flags;
}

bool v2_storage_commit(const v2_record_t *record)
{
    const bool stopping = (record->flags & STOP_FLAGS) != 0;
    if (stopping) v2_storage_mark_stop(record->flags);
    if (!outputs_off() || !region_valid() || !v2_record_valid(record) || generation == UINT32_MAX) {
        return false;
    }

    const unsigned next_slot = active_slot == 0 ? 1u : 0u;
    const v2_slot_pages_t *readback = slot_pages(next_slot);
    const uint32_t offset = (uint32_t)((uintptr_t)readback - XIP_BASE);
    const v2_slot_record_t next = {.generation = generation + 1u, .record = *record};
    v2_slot_pages_t pages;
    v2_slot_encode(&pages, &next);

    /* This Arduino-Pico target does not launch core 1 and does not use an RTOS.
     * Mask core 0 interrupt handlers around each SDK RAM/ROM operation. The normal
     * watchdog resumes before returning, and its longer budget is only used with all outputs off. */
    watchdog_enable(FLASH_WATCHDOG_MS, false);
    if (stopping && active_slot >= 0 && !write_stop_marker(record->flags)) {
        watchdog_enable(NORMAL_WATCHDOG_MS, false);
        return false;
    }
    uint32_t interrupts = save_and_disable_interrupts();
    flash_range_erase(offset, FLASH_SECTOR_SIZE);
    flash_range_program(offset, pages.data, FLASH_PAGE_SIZE);
    restore_interrupts(interrupts);

    /* Never publish a new generation with stale protection pages. */
    bool verified = memcmp(readback->data, pages.data, FLASH_PAGE_SIZE) == 0 &&
        memcmp(readback->stop, pages.stop, FLASH_PAGE_SIZE) == 0 &&
        memcmp(readback->trip, pages.trip, FLASH_PAGE_SIZE) == 0;
    if (verified) {
        interrupts = save_and_disable_interrupts();
        flash_range_program(offset + FLASH_PAGE_SIZE, pages.commit, FLASH_PAGE_SIZE);
        restore_interrupts(interrupts);
        v2_slot_record_t decoded;
        verified = memcmp(readback->commit, pages.commit, FLASH_PAGE_SIZE) == 0 &&
            v2_slot_decode(&decoded, readback) && decoded.generation == next.generation;
    }
    watchdog_enable(NORMAL_WATCHDOG_MS, false);

    if (verified) {
        watchdog_hw->scratch[1] = 0;
        active_slot = (int)next_slot;
        generation = next.generation;
    }
    return verified;
}
