// Records shaped like a real two days of `sweep.kept`: the reasons and their shares, made-up paths.
import type {Kept} from '../src/kept.ts';

const REASONS: [string, number][] = [
  ['written_in_the_last_4_days', 149], ['files_git_cannot_judge_written_under_24_h_ago', 102],
  ['nothing_marks_it_as_an_agent_s_work', 50], ['496_small_files_and_folders_left_loose', 1], ['dirty', 14], ['has_ignored_files', 14],
  ['its_session_is_live', 12], ['unpushed', 5], ['in_use', 5], ['in_use_by_pid', 3],
  ['git_status_porcelain_untracked_files_normal_igno', 3], ['unproven_no_such_file_or_directory_os_error_2', 10],
  ['idle_too_short_goes_at_2026_12_24_09_28_utc', 6], ['down_only_2h19m', 3], ['down_only_44m20s', 2],
  ...Array.from({length: 26}, (_, i): [string, number] => [`agent_studio_shop_s_${200 + i}_is_up_in_it`, 1]),
  ['submodule_src_platform_not_checked_out', 2], ['a_new_reason_no_board_knows', 1],
];

export const keptRecords = (now = Date.now()): Kept[] =>
  REASONS.flatMap(([reason, count], r) => Array.from({length: count}, (_, i): Kept => ({
    at: new Date(now - ((r + i) % 30) * 3_600_000).toISOString(),
    host: i % 7 === 0 ? 'mini' : 'studio',
    path: `/var/fleet/scratch/${r}-${i}/work`,
    reason,
    ...((r + i) % 11 === 0 ? {} : {bytes: (((r * 7 + i * 13) % 90) + 1) * 1e8}),
  })));
