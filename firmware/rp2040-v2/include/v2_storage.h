#ifndef HWCC_V2_STORAGE_H
#define HWCC_V2_STORAGE_H

#include "controller_v2.h"

#define V2_STORAGE_PAGE_SIZE 256u
#define V2_STORAGE_SECTOR_SIZE 4096u

typedef struct {
    uint8_t data[V2_STORAGE_PAGE_SIZE];
    uint8_t commit[V2_STORAGE_PAGE_SIZE];
    /* One-way stop intent, programmed in the active sector before erasing its peer. */
    uint8_t stop[V2_STORAGE_PAGE_SIZE];
    /* A later overcurrent trip never has to rewrite the first intent. */
    uint8_t trip[V2_STORAGE_PAGE_SIZE];
} v2_slot_pages_t;

typedef struct {
    uint32_t generation;
    v2_record_t record;
} v2_slot_record_t;

typedef enum {
    V2_STORAGE_EMPTY,
    V2_STORAGE_LOADED,
    V2_STORAGE_RECOVERED,
    V2_STORAGE_CORRUPT,
    V2_STORAGE_INVALID_LAYOUT,
} v2_storage_load_t;

/* One 256-byte page of checksummed data and one page of commit metadata. */
void v2_stop_page(uint8_t page[V2_STORAGE_PAGE_SIZE], uint8_t flags);
bool v2_stop_pending(const uint8_t page[V2_STORAGE_PAGE_SIZE]);
void v2_recover_stop(v2_record_t *record, uint8_t flags);
void v2_slot_encode(v2_slot_pages_t *pages, const v2_slot_record_t *slot);
bool v2_slot_decode(v2_slot_record_t *slot, const v2_slot_pages_t *pages);

/* Active slot is -1 if no trustworthy record exists. The selected generation
 * still includes any tied trustworthy generations so provisioning supersedes them. */
v2_storage_load_t v2_slot_select(v2_slot_record_t *selected, int *active_slot,
                                 const v2_slot_pages_t *first, const v2_slot_pages_t *second);

v2_storage_load_t v2_storage_load(v2_record_t *record);
void v2_storage_mark_stop(uint8_t flags);
bool v2_storage_commit(const v2_record_t *record);

#endif
