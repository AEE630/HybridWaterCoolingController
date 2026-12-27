//! The M2 ledger: legacy cases this crate does **not** port yet.
//!
//! The ledger is now **empty**. M4-S6 closes its last entry,
//! `the_self_test_and_clear_latch_frames_survive_synthesis_unchanged`:
//!
//! * the `clear_latch` half became live in `control.rs`
//!   (`clear_latch_writes_only_the_whole_byte_zero_shape_and_says_so`) during M2;
//! * the `self_test` half is the property that the dedicated bit3 frame is legal
//!   `0/0/0 + 0x08` and synthesis never touches it. That is live in `command.rs`
//!   (`a_bit3_frame_is_never_synthesized`), and M4-S6's read-only `self_test`
//!   command exercises the same builder/validator locally without writing.
//!
//! Do not use this file to park a case silently: an ignored placeholder asserts
//! nothing, so the step that owns a surface must add a live test or state the
//! refusal in its own module.
