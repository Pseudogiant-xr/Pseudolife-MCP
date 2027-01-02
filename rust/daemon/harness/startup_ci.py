"""Run startup hydration parity on CI's prepared disposable PostgreSQL fixture.

The caller supplies the test-login environment and may set CARGO_TARGET_DIR.
This helper checks generated schema inputs, runs schema and startup fixture unit tests,
builds the native daemon test executable, and checks startup goldens and mutants.
It does not provision PostgreSQL; part 2 builds the small embedding fixture
models the clock retry and the shadow tests load. CI splits the cells
over two shards with --part (startup_cases.part_cases): part 1 runs only its
cases; part 2 runs the rest with the mutants, the clock retry, the writer guard
and the read-only shadow's incremental-refresh database tests.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path

_DATABASE_TURN_MARKER = Path.home() / ".pseudolife-mcp/locks/test-postgres.turn-enabled"
import re
import subprocess
import sys
import tempfile
import time

from schema_ci import build_command, test_artifact

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
# Tests vary this selector without changing how dependencies detect the OS.
PLATFORM = sys.platform
# The read-only shadow's incremental-refresh database tests: the store
# level (rust/daemon/src/shadow_tests.rs) and through Service::init
# (rust/daemon/src/service_shadow_tests.rs), `db_` prefix. A test whose
# inputs are missing panics, and the run must report this many passed.
SHADOW_DB_FILTERS = ("shadow::tests::db_", "service::shadow_refresh_tests::db_",
                     "service::shadow_refresh_tests::storable::db_", "service::shadow_refresh_tests::old_names::db_",
                     "service::shadow_refresh_tests::repeat::db_")
SHADOW_DB_TESTS = 58
# 2026-11-06, Windows workstation: the first twelve took about 6 s in a debug
# build. Hosted Windows runners are several times slower and each test
# opens its own session; 600 s bounds a hang while leaving the part-2
# step (26 minutes, about 13 used by the cells) its margin.
SHADOW_TIMEOUT_S = 600
# The writer guard's own two tests.
WRITER_GUARD_TEST = "bank::startup_tests::db_seating_recovers_an_abandoned_writer_transaction"
HYDRATION_TEST = "bank::startup_tests::db_hydration_preserves_rows_vectors_and_seating_stamps"
# Random operations against a small model; random_bank.py runs more of them.
RANDOM_BANK_TEST = "dream::run::preimage_tests::rollback_recorded::random_bank::bank_operations"
BANK_IDENTITY_CHECKS = (
    RANDOM_BANK_TEST,
    # Document replacement through the tools, each on its own bank.
    "documents::ingest_tests::names_and_headers_do_not_identify_a_document",
    "documents::ingest_tests::a_scratch_file_keeps_each_label",
    "documents::ingest_tests::a_shorter_revision_replaces_only_its_own_chunks",
    "documents::ingest_tests::a_failed_replacement_keeps_the_whole_old_document",
    "documents::ingest_tests::pathless_chunks_survive_and_the_caller_is_warned",
    "documents::ingest_tests::an_empty_read_warns_and_keeps_the_text",
    "documents::ingest_tests::a_link_follows_the_target_and_a_move_keeps_the_old_copy",
    # Not an identity check, but the same fixture: a disposable bank and the
    # offline embedder through a whole Service.
    "service::tests::a_refused_access_count_sync_is_retried_by_the_next_autosave",
    # Why a bank is refused, as /health and a search say it.
    "health::refusal_tests::health_and_search_say_why_the_bank_is_refused",
    "service::tests::the_reaper_brings_the_bank_up_once_its_lease_is_free",
    "service::tests::board_contexts_publish_one_identity_to_health",
    "service::tests::memory_tools_work_while_bank_identity_is_blocked",
    "service::tests::bank_identity_retry_wakes_on_storage_republish",
    # Issue #1724: one project's peers, however its name is capitalised.
    "board::roster_db_tests::a_list_by_project_shows_every_spelling_of_its_name",
    # Not an identity check, but the same fixture: a disposable bank and the
    # offline embedder through a whole Service.
    "service::tests::writes_embed_before_taking_the_write_lock",
    # w2e store-capacity, -gate, -exact-duplicates, -defaults and -reaper: which
    # entry a full band drops, the order of the admission gates, what a store
    # keeps and which session's root it is attributed to.
    "store::gate_tests::a_full_band_drops_the_cheapest_source_and_never_the_new_entry",
    "store::gate_tests::the_gates_decide_in_the_recorded_order",
    "store::gate_tests::an_exact_repeat_is_filtered_meta_with_the_word_for_word_note",
    "store::gate_tests::a_default_store_keeps_what_it_was_given_and_its_session",
    # Memory writes, search and Console requests on isolated banks.
    "store::gate_tests::behaviour_tests::disabled_lessons_refuse_the_signal_even_with_usable_ids",
    "store::gate_tests::behaviour_tests::disabling_the_log_keeps_signals_and_explicit_reinforcement",
    "store::gate_tests::behaviour_tests::a_correction_bypasses_the_novelty_gate",
    "store::gate_tests::behaviour_tests::rejected_replacements_leave_all_sources_and_traces_live",
    "store::gate_tests::behaviour_tests::hiding_traces_still_invalidates_the_replaced_source",
    "store::gate_tests::behaviour_tests::a_zero_confirmation_limit_forgets_every_match_only",
    "store::gate_tests::behaviour_tests::candidate_groups_respect_the_anchor_and_filters",
    "store::gate_tests::behaviour_tests::a_search_alone_does_not_checkpoint_counters",
    "store::gate_tests::behaviour_tests::reingest_updates_the_first_chunk_and_removes_the_old_tail",
    "store::gate_tests::behaviour_tests::a_lesson_joins_history_even_when_search_does_not_log",
    "store::gate_tests::behaviour_tests::the_last_hop_survives_a_wide_first_hop",
    "store::gate_tests::behaviour_tests::small_expansion_and_entity_budgets_bound_the_walk",
    "store::gate_tests::behaviour_tests::a_total_search_ceiling_reports_the_cutoff",
    "store::gate_tests::behaviour_tests::zero_search_limits_allow_the_walk_to_finish",
    "store::gate_tests::behaviour_tests::fetching_a_note_shows_its_facts_and_credits_one_search_once",
    "store::gate_tests::behaviour_tests::stats_count_queries_reads_interactions_and_frequently_served_notes",
    "routes::console::bank_tests::behaviour_tests::non_text_fact_values_keep_their_types",
    "routes::console::bank_tests::behaviour_tests::a_null_fact_never_replaces_the_value_or_enters_its_history",
    "routes::console::bank_tests::behaviour_tests::forgetting_a_slot_clears_only_its_own_read_count",
    "routes::console::bank_tests::behaviour_tests::corrections_and_merges_validate_every_selector_before_retirement",
    "routes::console::bank_tests::behaviour_tests::a_merge_checks_content_before_converting_its_source",
    "routes::console::bank_tests::behaviour_tests::malformed_graph_edits_do_not_reach_the_graph",
    "routes::console::bank_tests::behaviour_tests::a_disabled_board_shows_neither_peers_nor_maintainer_mail",
    "routes::console::bank_tests::behaviour_tests::maintainer_reads_require_board_admission",
    "routes::console::bank_tests::behaviour_tests::searches_still_answer_with_logging_and_facts_disabled",
    "routes::console::bank_tests::behaviour_tests::each_search_logs_one_event_on_either_side_of_the_confidence_floor",
    "routes::console::bank_tests::behaviour_tests::an_expired_pointer_yields_to_request_session_headers",
    "routes::console::bank_tests::behaviour_tests::a_search_keeps_to_the_settings_and_the_board_wants_an_address",
    "routes::console::bank_tests::behaviour_tests::stored_numbers_leave_a_search_as_python_wrote_them",
    "routes::signin::tests::a_browser_session_cannot_report_an_agent_wake",
    # A full band drops a note only with the commit that saves the next one.
    "store::save_tests::a_note_that_cannot_be_stored_is_refused_and_removes_nothing",
    "store::save_tests::a_save_that_fails_keeps_the_older_note",
    "store::save_tests::a_drop_that_was_committed_is_counted_once",
    "store::save_tests::an_older_note_stays_until_the_new_one_is_saved",
    # The calls that write in most places: committed, the answer lost.
    "store::lost_answer_tests::a_correction_whose_answer_is_lost_is_whole",
    "store::lost_answer_tests::a_consolidation_whose_answer_is_lost_is_whole",
    "store::lost_answer_tests::a_reinstatement_whose_answer_is_lost_is_whole",
    "store::lost_answer_tests::a_forget_whose_answer_is_lost_is_whole",
    "store::lost_answer_tests::a_world_restore_whose_answer_is_lost_is_whole",
    "store::lost_answer_tests::a_restored_duplicate_whose_answer_is_lost_is_whole",
    "store::lost_answer_tests::a_restored_duplicate_whose_session_ends_is_whole",
    "dream::stages::tests::inference_reads_outcomes_once_and_takes_the_oldest_eight_sessions",
    "dream::stages::tests::a_digest_that_cannot_be_saved_drops_no_older_note",
    # A replaced note whose text is live again is found through the live one.
    "search::live_copy_tests::a_note_corrected_there_and_back_is_found_again",
    "search::live_copy_tests::a_replaced_note_saved_again_is_found_again",
    # Issue #2559: a search after any change answers like a fresh bank.
    "search::word_count_tests::every_search_between_changes_answers_like_a_fresh_bank",
    # Issue #2437: every memory tool takes the session handle.
    "mcp::handle_tests::the_hook_names_both_exact_episode_filters",
    "mcp::handle_tests::the_session_handle_is_never_a_delete_selector",
    "mcp::handle_tests::a_read_takes_the_handle_and_records_the_episode_it_names",
    "mcp::handle_tests::a_write_takes_the_handle_as_memory_store_does",
    "mcp::handle_tests::the_board_list_ignores_the_handle",
    "mcp::handle_tests::the_handle_of_a_session_start_inside_a_sub_task_names_the_session",
    # w2e cortex-auto-promote*: what a store promotes to the cortex.
    "store::promotion_tests::a_store_promotes_its_slots_and_postgresql_keeps_them",
    "store::promotion_tests::a_promoted_scalar_never_overwrites_a_set",
    "store::promotion_tests::promote_confidence_is_the_promoted_confidence",
    "store::promotion_tests::nothing_is_promoted_with_auto_promote_off",
    "store::promotion_tests::nothing_is_promoted_with_the_cortex_off",
    "store::promotion_tests::a_gate_refusal_still_promotes_and_a_meta_refusal_never_does",
    # w2e config-live-*: a live /api/config patch reaches the code acting on it.
    "config_io::live_tests::compaction_enabled_by_a_live_patch_compacts_on_the_next_sweep",
    "config_io::live_tests::keep_per_slot_lowered_by_a_live_patch_compacts_on_the_next_sweep",
    "config_io::live_tests::min_age_days_lowered_by_a_live_patch_compacts_on_the_next_sweep",
    "config_io::live_tests::runs_keep_and_retrieval_retention_follow_live_patches",
    "config_io::live_tests::a_refused_prune_changes_nothing_and_the_next_sweep_does_it",
    "config_io::live_tests::the_surprise_threshold_follows_a_live_patch",
    "config_io::live_tests::signal_retention_follows_a_live_patch",
    # Issue #2550: a save beside a dream, a judge and a sweep tick, and the
    # dream and deep dream settings at work without a restart.
    "config_io::live_dream_tests::a_running_dream_finishes_as_it_started_and_the_next_one_uses_the_save",
    "config_io::live_dream_tests::a_model_saved_while_a_tick_judges_is_the_one_its_dream_uses",
    "config_io::live_dream_tests::dreaming_switched_off_while_a_tick_judges_starts_no_dream",
    "config_io::live_dream_tests::a_save_while_a_tick_asks_whether_a_dream_is_due_counts_for_that_dream",
    "config_io::live_dream_tests::the_dream_settings_reach_the_next_dream",
    "config_io::live_dream_tests::the_digest_settings_reach_the_next_dream",
    "config_io::live_dream_tests::the_deep_dream_settings_reach_the_next_run",
    # Issue #2547: automatic dreams, the safety snapshot and tracking errors.
    "config_io::live_dream_tests::sweeps::a_failed_snapshot_leaves_the_graph_untouched_and_due",
    "config_io::live_dream_tests::sweeps::a_cautious_apply_keeps_the_link_and_files_no_analyzer_pair",
    "config_io::live_dream_tests::sweeps::the_sweep_snapshots_and_applies_a_due_deep_dream_once",
    "config_io::live_dream_tests::sweeps::the_sweep_files_lookalikes_and_closes_only_decided_pairs",
    "config_io::live_dream_tests::sweeps::the_sweep_commits_a_full_batch_and_moves_the_cursor",
    "config_io::live_dream_tests::sweeps::health_names_a_tracking_failure_without_degrading_the_bank",
    # Issue #1515: the hook's project picks the briefing's lessons.
    "service::tests::the_hook_route_chooses_the_sent_projects_lessons",
    # Issue #2269: a lesson follows the project its session recorded.
    "service::tests::lessons_follow_the_project_their_session_recorded",
    # Issue #2269: a dream batch with an outcome of unknown project is no
    # project's own lesson.
    "service::tests::a_dream_batch_with_an_outcome_of_unknown_project_is_not_the_projects_own",
    "dream::run::preimage_tests::a_forget_while_a_claim_waits_for_the_lock_is_not_its_pre_image",
    "dream::run::preimage_tests::each_claim_writer_journals_the_slot_it_found",
    # Issue #2377: forgetting a note retires only what that note supplied.
    "dream::run::preimage_tests::forgetting_a_traced_note_keeps_the_members_it_never_supplied",
    "dream::run::preimage_tests::forgetting_the_only_source_of_dreamed_members_retires_them",
    "dream::run::preimage_tests::forgetting_a_traced_note_keeps_a_scalar_rewritten_by_hand",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_without_traces",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_with_traces",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_by_trace_alone",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_by_stored_record",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_on_retry",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_needs_a_save_answer",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_before_commit",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_after_commit",
    "dream::run::preimage_tests::forget_sources::journal::forget_pending_changes_leaves_other_slots_alone",
    "dream::run::preimage_tests::forget_sources::journal::a_trace_under_an_old_name_reaches_the_removed_member",
    "dream::run::preimage_tests::forget_sources::journal::a_disconnect_after_forget_commit_stops_digest_writes",
    "dream::run::preimage_tests::forget_sources::journal::a_disconnect_before_forget_commit_allows_digest_writes",
    "dream::run::preimage_tests::forget_sources::journal::replacing_a_digest_stops_extraction_but_preserves_undo_sources",
    "dream::run::preimage_tests::forget_sources::journal::forget_clears_both_sides_and_undo_keeps_the_earlier_sources",
    "dream::run::preimage_tests::forget_sources::journal::confirmations_survive_until_the_last_source_goes",
    "dream::run::preimage_tests::forget_sources::journal::a_refused_scrub_or_delete_rolls_back_the_other",
    "dream::run::preimage_tests::forget_sources::journal::a_trace_alone_finds_the_slot_after_an_upgrade",
    "dream::run::preimage_tests::forget_sources::journal::no_trace_is_needed_to_clear_a_claim_or_an_echo",
    "dream::run::preimage_tests::forget_sources::journal::unattributed_claims_and_events_check_the_entire_batch",
    "dream::run::preimage_tests::forget_sources::journal::a_missing_batch_note_counts_even_after_a_lost_reply",
    "dream::run::preimage_tests::forget_sources::journal::undo_reloads_every_row_in_the_slot_before_reversing_it",
    "dream::run::preimage_tests::forget_sources::journal::a_forget_keeps_an_evicted_predecessor_and_an_independent_member",
    "dream::run::preimage_tests::forget_sources::journal::a_contender_forgotten_after_undo_is_absent_from_the_reply",
    "dream::run::preimage_tests::forget_sources::fact_copies::an_uncited_confirmation_does_not_block_a_later_add_after_forget",
    "dream::run::preimage_tests::forget_sources::fact_copies::forgetting_oak_keeps_another_entitys_records",
    "dream::run::preimage_tests::forget_sources::fact_copies::forgetting_oak_keeps_maples_records",
    "dream::run::preimage_tests::forget_sources::fact_copies::the_journal_uses_the_same_slot_name_as_undo_after_an_upgrade",
    "dream::run::preimage_tests::forget_sources::fact_copies::only_surviving_facts_block_reinstating_a_corrected_source",
    "dream::run::preimage_tests::forget_sources::fact_copies::fact_forget_erases_matching_corrections_including_identical_signals",
    "dream::run::preimage_tests::forget_sources::fact_copies::a_reused_slot_has_no_old_evidence_but_the_dream_remembers_the_read",
    "dream::run::preimage_tests::forget_sources::fact_copies::a_refused_signal_delete_keeps_the_fact_and_log",
    "dream::run::preimage_tests::forget_sources::fact_copies::a_trace_waiting_to_be_written_cannot_attach_to_a_reused_slot",
    "dream::run::preimage_tests::forget_sources::fact_copies::forgetting_a_list_blocks_replay_without_losing_a_second_member",
    "dream::run::preimage_tests::forget_sources::fact_copies::an_undo_cannot_apply_a_forgotten_journal_to_a_new_value",
    "dream::run::preimage_tests::forget_sources::copies::forget_removes_the_event_and_undo_tolerates_its_absence",
    "dream::run::preimage_tests::forget_sources::copies::correction_invalidates_the_date_and_blocks_late_events",
    "dream::run::preimage_tests::forget_sources::copies::forgetting_a_replacement_keeps_its_predecessor_retired_without_a_preview",
    "dream::run::preimage_tests::forget_sources::copies::a_refused_event_delete_leaves_the_note_and_event_together",
    "dream::run::preimage_tests::forget_sources::copies::a_forget_after_the_event_commits_strips_its_journal_row",
    "dream::run::preimage_tests::forget_sources::copies::an_undo_waiting_on_a_forget_never_names_the_actor",
    "dream::run::preimage_tests::forget_sources::a_member_two_notes_supplied_outlives_forgetting_one",
    "dream::run::preimage_tests::forget_sources::both_halves_retire_the_same_records_and_survive_a_save_and_a_hydration",
    "dream::run::preimage_tests::forget_sources::a_record_written_before_the_fix_is_kept_and_named_whatever_its_tokens_say",
    "dream::run::preimage_tests::forget_sources::on_a_bank_written_before_the_fix_forget_keeps_and_names_the_list",
    "dream::run::preimage_tests::forget_sources::on_a_bank_written_before_the_fix_forget_keeps_and_names_a_hand_value",
    "dream::run::preimage_tests::forget_sources::the_kept_list_names_twenty_and_counts_them_all",
    "dream::run::preimage_tests::forget_sources::a_forget_saves_the_slots_held_ahead_of_postgresql_first",
    "dream::run::preimage_tests::forget_sources::a_slot_the_forget_does_not_touch_never_blocks_it",
    "dream::run::preimage_tests::forget_sources::a_slot_only_postgresql_still_ties_to_the_note_is_saved_first",
    "dream::run::preimage_tests::forget_sources::a_forget_that_cannot_save_its_slots_deletes_nothing_and_counts_it",
    "dream::run::preimage_tests::forget_sources::an_unsourced_claim_leaves_the_member_it_confirms_unknown",
    "dream::run::preimage_tests::forget_sources::an_exempt_confirm_does_not_keep_a_member_through_a_forget_of_its_note",
    "dream::run::preimage_tests::forget_sources::a_claim_from_a_digest_the_forget_retired_writes_nothing",
    "dream::run::preimage_tests::forget_sources::a_rollback_restores_the_sources_a_value_had",
    "dream::run::preimage_tests::forget_sources::a_rollback_after_a_forget_does_not_bring_back_a_replaced_value_only_that_note_supplied",
    "dream::run::preimage_tests::forget_sources::a_rollback_after_a_forget_does_not_bring_back_a_removed_member_only_that_note_supplied",
    "dream::run::preimage_tests::forget_sources::a_rollback_after_a_forget_does_not_re_park_a_contender_only_that_note_supplied",
    "dream::run::preimage_tests::forget_sources::a_rollback_after_a_forget_does_not_unwind_a_conversion_into_that_notes_value",
    "dream::run::preimage_tests::forget_sources::a_rollback_after_a_forget_unwinds_a_conversion_a_hand_confirm_backs",
    # What a dream rollback reverses, and the Console dream and read routes
    # on a bank, with expected values from the w2e recordings retired in
    # December 2026 (#1378).
    "dream::run::preimage_tests::rollback_recorded::a_rollback_reverses_each_write_of_the_recorded_dream_pass",
    "dream::run::preimage_tests::rollback_recorded::a_rollback_unwinds_a_conversion_reparks_a_settled_contender_and_restores_a_member",
    "dream::run::preimage_tests::rollback_recorded::a_rollback_respects_writes_made_after_the_pass",
    "dream::run::preimage_tests::rollback_recorded::a_rollback_retires_a_quarantine_promotion_onto_an_empty_slot",
    "dream::run::preimage_tests::rollback_recorded::a_rollback_restores_the_value_a_quarantine_promotion_replaced",
    # A dream promotes only the parked value it looked at.
    "dream::run::preimage_tests::rollback_recorded::a_dream_does_not_promote_a_spelling_written_after_it_looked",
    "dream::run::preimage_tests::rollback_recorded::a_dream_promotes_the_parked_value_nobody_changed_meanwhile",
    "dream::run::preimage_tests::rollback_recorded::a_rollback_is_refused_behind_a_newer_failed_or_running_run",
    "dream::run::preimage_tests::rollback_recorded::a_rollback_reports_a_failed_save_or_delete_and_the_next_one_finishes_it",
    # Issue #2842: a correction outlives an older note.
    "dream::run::preimage_tests::rollback_recorded::older_note::a_correction_made_after_the_note_stays",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_claim_that_names_no_note_waits_beside_a_later_correction",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_correction_made_after_every_note_stays",
    "dream::run::preimage_tests::rollback_recorded::older_note::notes_newer_than_the_correction_still_update_it",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_claim_that_names_no_note_waits_for_no_other_reason",
    "dream::run::preimage_tests::rollback_recorded::older_note::an_entry_that_waits_comes_back_to_an_empty_list_as_an_entry",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_note_newer_than_the_correction_still_updates_it",
    "dream::run::preimage_tests::rollback_recorded::older_note::an_older_note_promotes_no_parked_value_over_a_correction",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_claim_that_names_no_note_promotes_no_parked_value_over_a_correction",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_newer_note_still_promotes_a_parked_value",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_promotion_shuts_out_no_newer_note",
    "dream::run::preimage_tests::rollback_recorded::older_note::a_correction_holds_over_a_restart_while_older_notes_wait",
    # Issue #2721: an undo keeps what came after the dream.
    "dream::run::preimage_tests::rollback_recorded::later::undoing_a_conversion_keeps_a_later_value_beside_the_list",
    "dream::run::preimage_tests::rollback_recorded::later::undoing_a_conversion_is_not_held_up_by_an_older_value_that_came_back",
    "dream::run::preimage_tests::rollback_recorded::later::a_skip_never_quotes_a_forgotten_value_with_an_older_copy",
    "dream::run::preimage_tests::rollback_recorded::later::a_direct_removal_counts_even_when_undo_takes_the_last_member",
    "dream::run::preimage_tests::rollback_recorded::later::only_a_recorded_direct_removal_here_after_the_replacement_counts",
    "dream::run::preimage_tests::rollback_recorded::later::a_dream_removing_a_member_does_not_count_as_a_hand_clear",
    "dream::run::preimage_tests::rollback_recorded::later::a_hand_clear_survives_an_undone_insert",
    "dream::run::preimage_tests::rollback_recorded::later::a_hand_clear_survives_compaction",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_leaves_a_list_the_user_emptied_alone",
    "dream::run::preimage_tests::rollback_recorded::later::undo_does_not_mistake_an_undone_replacement_for_a_later_edit",
    "dream::run::preimage_tests::rollback_recorded::later::an_undone_list_conversion_does_not_block_an_older_undo",
    "dream::run::preimage_tests::rollback_recorded::later::a_dream_saves_a_pending_hand_edit_before_its_audit_survives_restart",
    "dream::run::preimage_tests::rollback_recorded::later::a_dream_stops_if_a_pending_hand_edit_still_cannot_be_saved_at_restart",
    "dream::run::preimage_tests::rollback_recorded::later::a_dream_waits_for_an_earlier_hand_edit_before_reading_notes",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_waits_for_an_earlier_hand_edit_at_restart",
    "dream::run::preimage_tests::rollback_recorded::later::a_dream_never_saves_an_older_history_over_an_unanswered_commit",
    "dream::run::preimage_tests::rollback_recorded::later::a_dream_never_saves_an_older_slot_over_an_unanswered_commit",
    "dream::run::preimage_tests::rollback_recorded::later::a_promotion_never_brings_back_a_value_dropped_by_an_unanswered_commit",
    "dream::run::preimage_tests::rollback_recorded::later::a_named_empty_failure_is_the_only_run_undone",
    "dream::run::preimage_tests::rollback_recorded::later::an_event_only_pass_never_undoes_the_previous_dream",
    "dream::run::preimage_tests::rollback_recorded::later::an_orphan_with_work_is_undoable_past_atomic_empty_runs",
    "dream::run::preimage_tests::rollback_recorded::later::an_empty_legacy_failure_warns_and_never_undoes_another_run",
    "dream::run::preimage_tests::rollback_recorded::later::a_legacy_undo_never_guesses_a_value_after_compaction",
    "dream::run::preimage_tests::rollback_recorded::later::a_hand_add_just_after_the_dreams_add_is_later_than_its_journal_row",
    "dream::run::preimage_tests::rollback_recorded::later::a_refused_journal_row_leaves_the_next_dream_the_original_value",
    "dream::run::preimage_tests::rollback_recorded::later::a_refused_journal_row_saves_neither_member_changes_nor_events",
    "dream::run::preimage_tests::rollback_recorded::later::a_failed_dream_can_be_undone_to_finish_an_older_undo",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_value_corrected_after_the_dream_filled_the_slot",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_never_overrules_a_correction_of_the_dreams_value",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_correction_of_a_value_promoted_onto_an_empty_slot",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_correction_of_a_value_promoted_over_another",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_leaves_parked_what_somebody_else_parked",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_never_rejects_a_contender_parked_while_it_ran",
    "dream::run::preimage_tests::rollback_recorded::later::an_unwind_whose_read_fails_leaves_the_list_whole",
    "dream::run::preimage_tests::rollback_recorded::later::an_unwind_whose_write_fails_leaves_the_list_whole",
    "dream::run::preimage_tests::rollback_recorded::later::a_second_undo_is_refused_while_one_runs",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_and_a_dream_never_run_together",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_marks_only_a_run_that_is_still_committed",
    "dream::run::preimage_tests::rollback_recorded::later::a_write_lands_while_an_undo_is_under_way",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_value_said_again_after_the_dream",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_tells_a_hand_mark_from_before_the_dream_from_one_after_it",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_value_whose_last_writer_cannot_be_told",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_whose_commit_fails_stops_and_the_next_one_does_the_rest",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_settles_a_contender_that_is_the_old_value",
    "dream::run::preimage_tests::rollback_recorded::later::an_unfinished_undo_is_finished_after_a_newer_dream_is_undone",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_value_a_promoted_note_said_again",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_member_said_again_through_the_unwinding",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_leaves_the_old_value_as_it_was_said_again",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_names_a_later_write_only_where_there_is_one",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_does_not_bring_back_a_deleted_slot_a_newer_dream_filled",
    "dream::run::preimage_tests::rollback_recorded::later::the_retention_prune_leaves_a_run_whose_undo_has_begun",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_saves_a_slots_audit_rows_with_the_slot",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_whose_commit_answer_is_lost_does_nothing_twice",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_whose_last_answer_is_lost_does_not_reach_the_dream_before",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_value_set_again_after_a_newer_dream_replaced_it",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_value_a_note_said_whose_history_is_compacted",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_value_a_nameless_note_said",
    "dream::run::preimage_tests::rollback_recorded::later::an_unfinished_undo_does_not_need_a_pruned_dreams_journal",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_puts_no_corrected_source_on_the_old_value",
    "dream::run::preimage_tests::rollback_recorded::later::a_value_put_back_and_then_made_a_list_entry_looks_no_newer",
    "dream::run::preimage_tests::rollback_recorded::later::an_add_beside_a_value_and_its_equal_entry_keeps_every_save",
    "dream::run::preimage_tests::rollback_recorded::later::undoing_an_add_beside_such_a_pair_keeps_the_value_and_who_said_it",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_that_stays_open_advises_no_edit",
    "dream::run::preimage_tests::rollback_recorded::later::an_unfinished_undo_keeps_its_history_behind_a_failed_dream",
    "dream::run::preimage_tests::rollback_recorded::later::undoing_two_runs_in_turn_undoes_both",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_a_contender_parked_after_the_dream",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_keeps_members_and_values_written_after_the_dream",
    "dream::run::preimage_tests::rollback_recorded::later::an_undo_does_not_bring_back_a_slot_deleted_after_the_dream",
    "routes::console::bank_tests::the_dream_route_accepts_each_recorded_body_shape",
    "routes::console::bank_tests::the_dream_route_limit_bounds_the_pull_as_python_int_reads_it",
    "routes::console::bank_tests::a_dream_request_while_one_runs_is_skipped_not_queued",
    "routes::console::bank_tests::console_reads_take_their_parameters_through_the_route",
    "routes::console::bank_tests::overview_distinguishes_an_empty_bank_from_one_it_cannot_open",
    "routes::console::bank_tests::episodes_report_the_total_before_the_limit",
    "routes::console::bank_tests::wiki_facts_name_their_own_history_slots",
    # Issue #2549: the Lessons page and the overview never hold the write lock
    # over a query per lesson or per session.
    "routes::console::bank_tests::a_lessons_page_reads_the_graph_as_often_whatever_the_number_of_lessons",
    "routes::console::bank_tests::an_overview_reads_the_outcomes_as_often_whatever_the_number_of_sessions",
    "routes::console::bank_tests::a_lessons_page_leaves_the_write_lock_free_while_it_reads_the_graph",
    "routes::console::bank_tests::a_lessons_page_marks_the_lessons_whose_facts_changed",
    "dream::run::preimage_tests::forget_sources::a_console_confirm_keeps_a_dreamed_value_through_a_forget",
    "dream::run::preimage_tests::forget_sources::a_console_accept_keeps_a_dreamed_contender_through_a_forget",
    "dream::run::preimage_tests::forget_sources::a_hand_set_add_keeps_a_dreamed_member_or_value_through_a_forget",
    "dream::run::preimage_tests::forget_sources::a_hand_confirm_of_a_contender_keeps_it_through_a_forget",
    "dream::run::preimage_tests::forget_sources::a_promoted_value_lasts_as_long_as_a_note_it_came_from",
    "dream::run::preimage_tests::forget_sources::forgetting_what_a_note_was_compacted_into_leaves_its_facts_alone",
    "dream::run::preimage_tests::forget_sources::a_forget_between_a_rollbacks_read_and_its_write_never_restores_the_token",
    "dream::run::preimage_tests::forget_sources::a_forget_between_a_member_replays_read_and_its_write_never_restores_the_token",
    "dream::run::preimage_tests::forget_sources::a_claim_whose_note_was_forgotten_mid_pass_writes_nothing_and_is_counted",
    "dream::run::preimage_tests::forget_sources::a_rollback_after_a_forget_restores_a_value_another_note_still_supplies",
    "dream::run::preimage_tests::forget_sources::a_rollback_after_a_forget_skips_an_unverified_prior_value",
    "dream::run::preimage_tests::forget_sources::a_rollback_restores_a_value_whose_note_the_capacity_limit_dropped",
    "dream::run::preimage_tests::forget_sources::a_forget_between_a_claims_write_and_its_trace_leaves_the_pass_running",
    "dream::run::preimage_tests::forget_sources::a_promotion_from_a_forgotten_note_resolves_nothing",
    "dream::run::preimage_tests::forget_sources::a_compaction_before_a_forget_keeps_what_a_rollback_restores_from",
    "dream::run::preimage_tests::forget_sources::a_compaction_after_a_forget_keeps_what_a_rollback_restores_from",
    "dream::run::preimage_tests::forget_sources::compaction_preserves_history_across_failures",
    "dream::run::preimage_tests::forget_sources::a_rollback_under_way_keeps_its_history_through_a_compaction",
    "dream::run::preimage_tests::forget_sources::with_traces_off_a_claim_whose_note_was_forgotten_mid_pass_writes_nothing",
    "dream::run::preimage_tests::forget_sources::a_quarantine_promotion_from_a_note_forgotten_mid_pass_promotes_nothing",
    # Issue #2352: the members hint's literal-gate exemption, contained-member
    # tally and ranking after a restart.
    "dream::run::members_hint_tests::only_an_add_of_a_current_member_passes_the_literal_gate",
    "dream::run::members_hint_tests::a_member_retired_while_an_exempt_add_waits_is_not_restored",
    "dream::run::members_hint_tests::the_literal_gate_exemption_is_off_with_the_hint",
    "dream::run::members_hint_tests::under_the_log_gate_an_exact_member_add_is_an_ordinary_add",
    "dream::run::members_hint_tests::with_the_hint_on_a_cited_add_still_traces",
    "dream::run::members_hint_tests::an_exempt_confirm_that_hits_mints_no_entity",
    "dream::run::members_hint_tests::a_missed_confirm_mints_no_entity",
    "dream::run::members_hint_tests::an_add_beside_a_contained_member_is_tallied",
    "dream::run::members_hint_tests::the_hint_ranks_hydrated_members_by_their_own_embedding",
    "read::fact_get::alias_tests::contenders_follow_the_slot_an_alias_read_returns",
    # Issue #2278: search shows a disputed set as memory_fact_get does.
    "fact_resolve::hint_tests::a_search_shows_a_contested_set_until_it_is_settled",
    # Issue #2392: a long rewrite's answer stays short through the tool.
    "fact_set::echo_tests::a_long_rewrite_answers_its_kind_and_lengths_through_the_tool",
    # A deliberate correction counts: another spelling, a shorter value.
    "fact_set::deliberate_tests::a_deliberate_correction_of_a_fact_counts",
    "fact_set::deliberate_tests::a_correction_replaces_a_value_said_many_times",
    "fact_set::deliberate_tests::a_weaker_writers_near_repeat_parks_and_names_what_it_pushed_out",
    "fact_set::deliberate_tests::a_dream_promotes_only_the_parked_value_it_looked_at",
    "fact_set::deliberate_tests::a_member_takes_a_new_spelling_and_keeps_it_after_a_restart",
    # Issue #1517: the dream status names what waits for a person.
    "dream::service::review_queue_tests::the_status_names_waiting_queues_and_failing_judges",
    # Issue #2610: a judge that keeps failing is left out for a while.
    "dream::service::review_queue_tests::a_judge_that_works_is_asked_while_another_waits",
    # Issue #1516: a merge keeps the folded entity's review rows.
    "dream::judge::merge_queue_tests::a_console_merge_accept_keeps_the_folded_entitys_review_rows",
    "dream::judge::merge_queue_tests::a_judge_merge_accept_keeps_the_folded_entitys_review_rows",
    "dream::judge::merge_queue_tests::a_deep_exact_merge_keeps_the_folded_entitys_review_rows",
    "dream::judge::merge_queue_tests::a_fold_closes_what_filing_would_refuse_on_the_new_pair",
    # Issue #2608: a link decision is atomic and a batch reports each result.
    "dream::judge::merge_queue_tests::accepts::a_failed_link_accept_leaves_no_edge_and_can_be_retried",
    "dream::judge::merge_queue_tests::accepts::a_batch_reports_the_failure_between_two_settled_links",
    "dream::judge::merge_queue_tests::accepts::a_failed_pair_dismissal_does_not_strengthen_the_link",
    "dream::judge::merge_queue_tests::accepts::a_failed_rejection_keeps_the_automatic_decision_active",
    # Issue #2289: an accept is recorded, applied and settled together or not
    # at all. Issue #2280: a merge keeps what its duplicate edges rested on.
    "dream::judge::merge_queue_tests::accepts::a_merge_accept_that_breaks_at_any_step_changes_nothing",
    "dream::judge::merge_queue_tests::accepts::a_merge_accept_cut_off_in_the_middle_changes_nothing",
    "dream::judge::merge_queue_tests::accepts::a_merge_accept_with_no_target_left_is_still_recorded",
    "dream::judge::merge_queue_tests::accepts::a_junk_accept_that_breaks_at_any_step_changes_nothing",
    "dream::judge::merge_queue_tests::accepts::an_automatic_junk_delete_and_its_record_go_together",
    "dream::judge::merge_queue_tests::accepts::a_forget_after_a_merge_does_what_it_would_have_done_before_it",
    # Issue #2607: a removed twin cannot erase an explicit statement.
    "dream::judge::merge_queue_tests::accepts::a_removed_twin_yields_only_to_a_stated_link_in_either_direction",
    # Issue #2609: preserve independent support alongside recorded notes.
    "dream::judge::merge_queue_tests::accepts::forgetting_a_note_keeps_independent_link_support",
    "dream::judge::merge_queue_tests::accepts::merged_link_keeps_support_when_forgetting_either_name",
    "dream::judge::merge_queue_tests::accepts::a_revived_link_starts_with_its_own_support",
    # What the deep dream merges on its own, what it queues instead, and what
    # its junk delete leaves alone.
    "dream::judge::merge_queue_tests::names::names_that_differ_stay_two_entities_and_are_queued_once",
    "dream::judge::merge_queue_tests::names::a_pair_told_apart_is_never_merged_by_itself",
    "dream::judge::merge_queue_tests::names::two_spellings_of_one_name_merge_and_their_links_join",
    "dream::judge::merge_queue_tests::names::an_entity_just_merged_into_is_not_deleted_as_junk",
    "dream::judge::merge_queue_tests::names::a_name_a_third_entity_answers_to_is_queued",
    "dream::judge::merge_queue_tests::names::a_junk_delete_counts_links_and_facts_again",
    "dream::judge::merge_queue_tests::names::a_name_told_apart_holds_the_spellings_that_share_no_words",
    "dream::judge::merge_queue_tests::names::many_names_with_the_same_words_are_queued_over_several_passes",
    "dream::judge::merge_queue_tests::names::the_orphan_sweep_leaves_an_entity_whose_pairs_wait",
    "dream::judge::merge_queue_tests::names::the_junk_judge_leaves_an_entity_with_an_alias",
    # Issue #2547, w2e judge-merge-*: what the merge judge's votes apply, what
    # it refuses, and which votes it clears and asks for again.
    "dream::judge::merge_queue_tests::votes::a_public_model_list_cannot_disqualify_a_keyed_vote",
    "dream::judge::merge_queue_tests::votes::a_public_model_list_cannot_reopen_a_keyed_reject",
    "dream::judge::merge_queue_tests::votes::trial_mode_records_every_vote_and_applies_none",
    "dream::judge::merge_queue_tests::votes::a_reject_applies_on_one_confident_vote_or_two_agreeing_ones",
    "dream::judge::merge_queue_tests::votes::two_votes_of_one_configured_model_authorise_nothing",
    "dream::judge::merge_queue_tests::votes::two_rejects_need_to_know_which_models_answered",
    "dream::judge::merge_queue_tests::votes::a_third_vote_settles_a_split_as_the_mode_allows",
    "dream::judge::merge_queue_tests::votes::a_tiebreak_by_the_first_judges_model_is_refused",
    "dream::judge::merge_queue_tests::votes::a_tiebreak_by_the_second_judges_model_is_refused",
    "dream::judge::merge_queue_tests::votes::a_tiebreak_by_an_unnamed_model_is_refused",
    "dream::judge::merge_queue_tests::votes::a_tiebreak_beside_an_unnamed_first_model_is_refused",
    "dream::judge::merge_queue_tests::votes::votes_count_only_from_known_and_different_models",
    "dream::judge::merge_queue_tests::votes::nothing_applies_on_the_vote_of_an_unnamed_second_model",
    "dream::judge::merge_queue_tests::votes::a_third_judge_set_to_the_first_model_is_never_called",
    "dream::judge::merge_queue_tests::votes::a_failed_later_opinion_is_asked_again_and_holds_nothing_up",
    "dream::judge::merge_queue_tests::votes::a_judge_that_keeps_failing_waits_and_one_answer_ends_the_pause",
    "dream::judge::merge_queue_tests::votes::a_setting_changed_and_changed_back_ends_a_judges_pause",
    "dream::judge::merge_queue_tests::votes::a_second_opinion_that_keeps_failing_waits_without_the_first",
    "dream::judge::merge_queue_tests::votes::new_evidence_reopens_an_automatic_reject",
    "dream::judge::merge_queue_tests::votes::votes_of_a_replaced_second_model_are_cleared_and_asked_again",
    "dream::judge::merge_queue_tests::votes::a_verdict_of_a_replaced_first_model_is_cleared_and_asked_again",
    "dream::judge::merge_queue_tests::votes::recorded_votes_apply_once_the_tiebreak_is_automatic",
    "dream::judge::merge_queue_tests::votes::a_same_words_pair_is_never_accepted_by_the_judge",
    # Issue #2270: a resolve hint names a call that works at its slot.
    "fact_resolve::hint_tests::following_a_resolve_hint_works_or_names_the_next_call",
    # Issue #2506: a change to one episode writes the rows PostgreSQL is not
    # known to hold, and leaves the bank as rewriting every row did.
    "episodes::save_tests::a_new_session_costs_the_same_whatever_the_bank_holds",
    "episodes::save_tests::a_start_that_was_not_saved_is_saved_by_the_next_change",
    "episodes::save_tests::a_start_whose_commit_went_unanswered_is_neither_lost_nor_repeated",
    "episodes::save_tests::an_idle_close_whose_answer_was_lost_is_saved_by_the_next_change",
    "episodes::save_tests::rows_lost_while_disconnected_come_back_with_the_next_change",
    "episodes::save_tests::a_shadow_reloads_what_a_save_wrote",
    "episodes::save_tests::a_dropped_write_is_made_again_even_when_the_change_was_undone",
    "episodes::save_tests::any_sequence_leaves_the_bank_as_rewriting_every_row_did",
    # A merge, rename or prune that PostgreSQL refuses fails and changes
    # nothing, and the same call again does its work.
    "episodes::save_tests::refused::a_refused_episode_call_changes_nothing_and_its_repeat_does_the_work",
    "episodes::save_tests::refused::an_episode_call_during_a_lost_commit_answer_never_works_from_old_memory",
    "episodes::save_tests::refused::another_episode_call_during_a_lost_commit_answer_never_works_from_old_memory",
    "episodes::save_tests::refused::an_episode_call_with_nothing_to_do_fails_on_a_lost_connection",
    "episodes::save_tests::refused::a_merge_into_an_episode_below_a_source_takes_the_place_of_the_source",
    "episodes::save_tests::refused::renaming_again_repairs_the_titles_left_on_notes",
    "episodes::save_tests::refused::a_close_whose_title_was_not_confirmed_leaves_one_title",
    # Text PostgreSQL cannot store: what the routes answer and a dream counts.
    "episodes::save_tests::storable::a_session_text_that_cannot_be_stored_is_refused_with_its_field",
    "episodes::save_tests::storable::a_fact_over_rest_is_stored_or_refused_with_its_field",
    "dream::run::preimage_tests::storable_claims::unread::an_incomplete_extractor_takes_no_memory_and_a_save_recovers",
    "dream::run::preimage_tests::storable_claims::unread::without_any_extractor_memories_wait_and_nothing_is_a_failure",
    "dream::run::preimage_tests::storable_claims::unread::a_memory_that_waited_for_a_model_changes_no_later_correction",
    "dream::run::preimage_tests::storable_claims::unread::an_unreadable_answer_pauses_and_only_an_honest_nothing_is_read",
    "dream::run::preimage_tests::storable_claims::unread::a_lone_bad_memory_is_set_aside_only_by_a_service_seen_working",
    "dream::run::preimage_tests::storable_claims::unread::a_model_that_never_answers_is_asked_less_and_less",
    "dream::run::preimage_tests::storable_claims::retry::a_lone_note_waits_for_the_model_and_then_yields_its_fact",
    "dream::run::preimage_tests::storable_claims::retry::an_unreadable_answer_names_the_note_and_the_next_one_is_read",
    "dream::run::preimage_tests::storable_claims::retry::all_failed_probes_hold_the_batch_until_one_note_works",
    "dream::run::preimage_tests::storable_claims::retry::automatic_dreams_share_a_pause_and_a_manual_run_can_recover",
    "dream::run::preimage_tests::storable_claims::retry::only_an_explicit_input_refusal_can_set_aside_a_lone_note",
    "dream::run::preimage_tests::storable_claims::retry::a_lost_acknowledgement_does_not_confirm_a_quarantine",
    "dream::run::preimage_tests::storable_claims::retry::two_unexplained_refusals_cannot_hide_a_readable_third_note",
    "dream::run::preimage_tests::storable_claims::retry::disabling_and_reenabling_dreams_clears_the_pause",
    "dream::run::preimage_tests::storable_claims::retry::ambiguous_probes_pause_even_after_a_batch_input_error",
    "dream::run::preimage_tests::storable_claims::retry::an_outage_mid_isolation_leaves_every_note_pending_for_recovery",
    "dream::run::preimage_tests::storable_claims::claims_that_cannot_be_stored_are_counted_with_their_field",
    "dream::run::preimage_tests::storable_claims::a_removal_under_names_that_cannot_be_stored_is_counted_too",
    "dream::run::preimage_tests::storable_claims::an_event_that_cannot_be_stored_is_counted_too",
    "dream::run::preimage_tests::storable_claims::a_restating_claim_is_checked_like_any_other",
    "dream::run::preimage_tests::storable_claims::a_lesson_that_cannot_be_stored_leaves_the_others",
    "dream::run::preimage_tests::storable_claims::a_refused_promotion_is_answered_as_no_promotion",
)


def shadow_fixture(root: Path) -> dict:
    """The embedder the service-level tests load: the tiny ONNX fixture at
    the bank's 1024 dimensions, and ONNX Runtime from its Python wheel."""
    from embedding_fixture import create
    import onnxruntime
    model = root / "model"
    create(model, dimension=1024)
    capi = Path(onnxruntime.__file__).parent / "capi"
    runtime = capi / "onnxruntime.dll" if os.name == "nt" else next(capi.glob("libonnxruntime.so.*"))
    return {"PL_SHADOW_EMBED_FIXTURE": str(model), "ORT_DYLIB_PATH": str(runtime)}


def print_partial(expired: subprocess.TimeoutExpired) -> None:
    """What a run printed before its time was up."""
    for stream, sink in ((expired.stdout, sys.stdout), (expired.stderr, sys.stderr)):
        if stream:
            print(stream if isinstance(stream, str) else stream.decode(errors="replace"),
                  end="", file=sink)


def shadow_refresh(binary: Path, env: dict, pg) -> dict:
    """Run the shadow refresh database tests on their own disposable bank."""
    name = pg.name(pg.PREFIX + "shadow_" + str(time.time_ns()))
    dsn = pg.create(name)
    try:
        with tempfile.TemporaryDirectory(prefix="pl-pgs-shadow-") as scratch:
            child = dict(env, PL_SHADOW_REFRESH_DSN=dsn, **shadow_fixture(Path(scratch)))
            child.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
            try:
                run = subprocess.run([str(binary), "--ignored", *SHADOW_DB_FILTERS, "--test-threads=1"],
                                     cwd=REPO, env=child, capture_output=True, text=True,
                                     timeout=SHADOW_TIMEOUT_S)
            except subprocess.TimeoutExpired as expired:
                print_partial(expired)
                print(f"shadow refresh tests timed out after {SHADOW_TIMEOUT_S} s", file=sys.stderr)
                return {"exit_code": None, "timed_out": True, "accepted": False}
            passed = re.search(r"test result: ok\. (\d+) passed", run.stdout)
            accepted = (run.returncode == 0 and passed is not None
                        and int(passed.group(1)) == SHADOW_DB_TESTS)
            if not accepted:
                print(run.stdout, end="")
                print(run.stderr, end="", file=sys.stderr)
            return {"exit_code": run.returncode, "accepted": accepted}
    finally:
        pg.drop(name)


def bank_identity_checks(binary: Path, env: dict, pg) -> dict:
    """Run the required identity and memory isolation tests on fresh banks."""
    result = {}
    for test in BANK_IDENTITY_CHECKS:
        name = pg.name(pg.PREFIX + "identity_" + str(time.time_ns()))
        dsn = pg.create(name)
        try:
            with tempfile.TemporaryDirectory(prefix="pl-pgs-identity-") as scratch:
                child = dict(env, PL_BANK_IDENTITY_TEST_DSN=dsn, **shadow_fixture(Path(scratch)))
                if test.endswith("::an_expired_pointer_yields_to_request_session_headers"):
                    child["PSEUDOLIFE_LEGACY_TRANSPORT_SESSION"] = "1"
                    child["PSEUDOLIFE_ACTIVE_SESSION_TTL_SECONDS"] = "1"
                child.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
                try:
                    run = subprocess.run([str(binary), "--ignored", "--exact", test, "--nocapture"],
                                         cwd=REPO, env=child, capture_output=True, text=True, timeout=60)
                except subprocess.TimeoutExpired as expired:
                    print_partial(expired)
                    print(f"{test} timed out after 60 s", file=sys.stderr)
                    result[test] = {"exit_code": None, "timed_out": True, "accepted": False}
                    continue
                accepted = run.returncode == 0 and "test result: ok. 1 passed;" in run.stdout
                if test.endswith("::a_lost_acknowledgement_does_not_confirm_a_quarantine"):
                    note = re.search(r"fixture note ID: (\d+)", run.stdout)
                    accepted = accepted and note is not None and (
                        f"dream: quarantine candidate memory IDs [{note[1]}] awaiting acknowledgement"
                        in run.stderr.splitlines()
                    )
                result[test] = {"exit_code": run.returncode, "accepted": accepted}
                if not accepted:
                    print(run.stdout, end="")
                    print(run.stderr, end="", file=sys.stderr)
        finally:
            pg.drop(name)
    return result


def writer_guard(binary: Path, env: dict, output: Path) -> int:
    """A canceled writer cannot absorb the next hydration stamp writes."""
    sys.path.insert(0, str(REPO))
    os.environ["PL_HARNESS_SLICE"] = "pgs"
    import pgdisposable as pg
    if pg.SLICE != "pgs":
        raise ValueError("writer guard requires the pgs fixture slice")
    result = {}
    for variant in ("control", "mutant"):
        name = pg.name(pg.PREFIX + str(time.time_ns()))
        dsn = pg.create(name)
        try:
            child = dict(env, PL_PGS_WRITER_GUARD_DSN=dsn)
            child.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
            if variant == "mutant":
                child["PSEUDOLIFE_DAEMON_MUTANT"] = "startup-skip-writer-guard"
            run = subprocess.run([str(binary), "--ignored", "--exact", WRITER_GUARD_TEST, "--nocapture"],
                cwd=REPO, env=child, capture_output=True, text=True, timeout=60)
            accepted = (run.returncode == 0 and "1 passed" in run.stdout if variant == "control" else
                        run.returncode != 0 and "seating inherited the abandoned transaction" in run.stderr
                        and '("retired", 1)' in run.stderr and "1 failed" in run.stdout)
            result[variant] = {"exit_code": run.returncode, "accepted": accepted}
        finally:
            pg.drop(name)
    name = pg.name(pg.PREFIX + "mutation_" + str(time.time_ns()))
    dsn = pg.create(name)
    try:
        child = dict(env, PL_PGS_MUTATION_DSN=dsn, PL_PGS_CASE="zero-timestamp-seating")
        child.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
        run = subprocess.run([str(binary), "--ignored", "--exact", HYDRATION_TEST, "--nocapture"],
            cwd=REPO, env=child, capture_output=True, text=True, timeout=60)
        accepted = run.returncode == 0 and "1 passed" in run.stdout
        result["hydration_rows"] = {"exit_code": run.returncode, "accepted": accepted}
        if not accepted:
            print(run.stdout, end="")
            print(run.stderr, end="", file=sys.stderr)
    finally:
        pg.drop(name)
    result["shadow_refresh"] = shadow_refresh(binary, env, pg)
    if PLATFORM == "linux":
        # These database checks cover shared SQL and service state. The
        # separately stressed pairing cases cover real daemons on Windows.
        result.update(bank_identity_checks(binary, env, pg))
    output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f"writer guard: {'0 diffs / mutant caught' if all(v['accepted'] for v in result.values()) else 'FAIL'}", flush=True)
    return int(not all(value["accepted"] for value in result.values()))


def main(argv: list[str] | None = None) -> int:
    # No abbreviations: a shortened flag must not select a recording mode.
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--out", type=Path, help="startup evidence JSON path (required)")
    parser.add_argument("--no-build", action="store_true", help="use an existing daemon test executable")
    parser.add_argument("--rust-test-bin", type=Path, help="test executable required with --no-build")
    parser.add_argument("--record-goldens", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--part", type=int, choices=(1, 2), help="run one CI part of the startup cells")
    parser.add_argument("--record-candidate", action="store_true",
                        help="re-record startup-hydration.json and clock-retry.json from the Rust candidate "
                             "(candidate_record.py): a dry run that exits 1 if anything would change, unless --write")
    parser.add_argument("--write", action="store_true", help="with --record-candidate: write the changed and new cases")
    args = parser.parse_args(argv)
    # Retired modes refuse first: before the database turn and any check.
    if args.record_goldens:
        import candidate_record
        parser.error(candidate_record.RECORD_GOLDENS_RETIRED)
    if args.out is None:
        parser.error("the following arguments are required: --out")
    if _DATABASE_TURN_MARKER.exists():
        _turn_sys = __import__("sys")
        _turn_root = str(__import__("pathlib").Path(__file__).resolve().parents[3])
        _turn_sys.path.insert(0, _turn_root)
        try:
            from rust.harness_support.database_turn import require_turn

            require_turn(holder="standalone database harness", contain=True)
        finally:
            _turn_sys.path.remove(_turn_root)
    if args.write and not args.record_candidate:
        parser.error("--write needs --record-candidate")
    if args.record_candidate:
        import candidate_record
        why = candidate_record.refuse_mutant_environment()
        if why:
            # Before the checks and the build, not only in the child.
            parser.error(why)
    if args.part and args.record_candidate:
        parser.error("--record-candidate records the complete startup matrix, not --part")
    if args.no_build != (args.rust_test_bin is not None):
        parser.error("--no-build and --rust-test-bin must be supplied together")

    env = dict(os.environ, PL_HARNESS_SLICE="pgs", CUDA_VISIBLE_DEVICES="-1",
               HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1")
    env["PYTHONPATH"] = str(REPO) + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
    try:
        for command in (
            [sys.executable, str(HERE / "gen_schema_sql.py"), "--check"],
            [sys.executable, "-m", "unittest", "discover", "-s", str(HERE), "-p", "test_schema_*.py"],
            [sys.executable, "-m", "unittest", "discover", "-s", str(HERE), "-p", "test_startup_*.py"],
        ):
            code = subprocess.run(command, cwd=REPO, env=env).returncode
            if code:
                return code

        if args.no_build:
            binary = args.rust_test_bin.resolve()
        else:
            build = subprocess.run(build_command(), cwd=REPO / "rust", env=env,
                                   stdout=subprocess.PIPE, text=True, encoding="utf-8")
            if build.returncode:
                for line in build.stdout.splitlines():
                    try:
                        message = json.loads(line)
                    except ValueError:
                        continue
                    rendered = message.get("message", {}).get("rendered")
                    if rendered:
                        print(rendered, end="", file=sys.stderr)
                return build.returncode
            binary = test_artifact(build.stdout)
        if not binary.is_file():
            raise ValueError("daemon test executable does not exist")

        output = args.out.resolve()
        output.parent.mkdir(parents=True, exist_ok=True)
        command = [sys.executable, str(HERE / "startup_cases.py"), "--rust-test-bin", str(binary)]
        if args.record_candidate:
            # Both goldens, whatever the first one's dry run says, so one run
            # shows every change; then check them (the recorder prints how).
            write = ["--write"] if args.write else []
            startup = subprocess.run([*command, "--record-candidate", *write, "--out", str(output)],
                                     cwd=REPO, env=env).returncode
            retry_output = args.out.resolve().with_name(args.out.stem + "-clock-retry" + args.out.suffix)
            retry = subprocess.run([sys.executable, str(HERE / "clock_retry_cases.py"), "--rust-test-bin",
                                    str(binary), "--record-candidate", *write, "--out", str(retry_output)],
                                   cwd=REPO, env=env).returncode
            return startup or retry
        if args.part:
            command += ["--part", str(args.part)]
        flags = ["--check-goldens"] + ([] if args.part == 1 else ["--mutants"])
        startup = subprocess.run([*command, *flags, "--out", str(output)], cwd=REPO, env=env).returncode
        if args.part == 1:
            return startup
        # A failed comparison keeps nothing below from running, so one run
        # shows every failure.
        retry_output = args.out.resolve().with_name(args.out.stem + "-clock-retry" + args.out.suffix)
        retry = [sys.executable, str(HERE / "clock_retry_cases.py"), "--rust-test-bin", str(binary)]
        retry_flags = ["--check-goldens", "--mutants"]
        clock_retry = subprocess.run([*retry, *retry_flags, "--out", str(retry_output)],
                                     cwd=REPO, env=env).returncode
        guard = writer_guard(binary, env,
                             args.out.resolve().with_name(args.out.stem + "-writer-guard" + args.out.suffix))
        return startup or clock_retry or guard
    except ValueError as error:
        print(f"startup CI refused: {error}", file=sys.stderr)
        return 1
    except OSError as error:
        print(f"startup CI could not run ({type(error).__name__})", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
