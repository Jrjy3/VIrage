// SPDX-License-Identifier: GPL-3.0-or-later
//! Every `invalid_reason` a run document can carry: one identifier each,
//! used by the `.asi` where it ends a run, listed in the result schema and
//! in the README (tests compare all three, so none can drift).

/// The hotkey was pressed during the run, or the series was cancelled.
pub const USER_ABORT: &str = "user_abort";
/// A pause menu, the front end or a system pause stopped the world during
/// the measurement.
pub const PAUSED: &str = "paused";
/// One frame took longer than 10 s, or no frame came for 15 s.
pub const ENGINE_STALL: &str = "engine_stall";
/// One streaming stall was longer than `max_streaming_pause_ms`.
pub const STREAMING_PAUSE_TOO_LONG: &str = "streaming_pause_too_long";
/// Any streaming stall while `strict_sys_pause = true`.
pub const STREAMING_PAUSE_STRICT: &str = "streaming_pause_strict";
/// The warm-up did not end within the route's warm-up time plus 60 s.
pub const WORLD_NOT_SETTLED: &str = "world_not_settled";
/// The requested weather is not one of the title's weather types: the run
/// would have flown in the title's changing weather.
pub const WEATHER_NOT_APPLIED: &str = "weather_not_applied";
/// No live world to start in (menu, loading) within the wait.
pub const WORLD_NOT_LIVE: &str = "world_not_live";
/// The player could not be carried along (for example, in a vehicle).
pub const PLAYER_FOLLOW_FAILED: &str = "player_follow_failed";
/// The player stopped following the camera during the measurement.
pub const PLAYER_FOLLOW_LOST: &str = "player_follow_lost";
/// The player could not be put back where the run started.
pub const RESTORE_FAILED: &str = "restore_failed";
/// The script thread never confirmed the restore.
pub const RESTORE_NOT_CONFIRMED: &str = "restore_not_confirmed";
/// The engine's frame clock went backwards during the measurement.
pub const CLOCK_ANOMALY: &str = "clock_anomaly";
/// More frames than the run's frame buffer holds.
pub const FRAME_BUFFER_FULL: &str = "frame_buffer_full";
/// An internal error disabled a hook (see the `PANIC` line in the log).
pub const INTERNAL_ERROR: &str = "internal_error";
/// The game unloaded BenchFlight or ended during the run.
pub const UNLOADED: &str = "unloaded";
/// The run before was never restored, so no new run may start.
pub const PREVIOUS_RUN_NOT_RESTORED: &str = "previous_run_not_restored";
/// A run was already active when this one should have started.
pub const RUN_ALREADY_ACTIVE: &str = "run_already_active";
/// Another run replaced this one while it was flown.
pub const RUN_REPLACED: &str = "run_replaced";

/// Every reason with its meaning, in the order the README lists them.
pub const ALL: [(&str, &str); 19] = [
    (PAUSED, "a pause menu, the front end or a system pause stopped the world during the measurement"),
    (ENGINE_STALL, "one frame took longer than 10 s, or no frame came for 15 s"),
    (
        STREAMING_PAUSE_TOO_LONG,
        "one streaming stall was longer than `max_streaming_pause_ms` (default 2000 ms)",
    ),
    (STREAMING_PAUSE_STRICT, "any streaming stall while `strict_sys_pause = true`"),
    (WORLD_NOT_SETTLED, "the warm-up did not end within the route's warm-up time plus 60 s"),
    (
        WEATHER_NOT_APPLIED,
        "the requested weather (INI or route) is not one of the title's weather types: the run ends in the warm-up instead of flying in changing weather",
    ),
    (WORLD_NOT_LIVE, "there was no live world to start in (menu, loading) within 120 s"),
    (PLAYER_FOLLOW_FAILED, "the player could not be carried along (for example, they sit in a vehicle)"),
    (PLAYER_FOLLOW_LOST, "the player stopped following the camera during the measurement"),
    (RESTORE_FAILED, "the player could not be put back where the run started"),
    (RESTORE_NOT_CONFIRMED, "the script thread never confirmed the restore"),
    (CLOCK_ANOMALY, "the engine's frame clock went backwards during the warm-up or the measurement"),
    (FRAME_BUFFER_FULL, "the run recorded more frames than its buffer holds"),
    (USER_ABORT, "cancelled with the hotkey"),
    (INTERNAL_ERROR, "an internal error disabled a hook; see the `PANIC` line in the log"),
    (UNLOADED, "the game unloaded BenchFlight or ended during the run"),
    (PREVIOUS_RUN_NOT_RESTORED, "the run before was never restored, so no new run was started"),
    (RUN_ALREADY_ACTIVE, "a run was still active when this one should have started"),
    (RUN_REPLACED, "another run replaced this one while it was flown"),
];

/// Whether `reason` is one of [`ALL`].
pub fn is_known(reason: &str) -> bool {
    ALL.iter().any(|(r, _)| *r == reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_unique_and_plain() {
        for (i, (a, meaning)) in ALL.iter().enumerate() {
            assert!(a.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{a}");
            assert!(!meaning.is_empty());
            assert!(ALL[i + 1..].iter().all(|(b, _)| a != b), "{a} twice");
        }
        assert!(is_known(USER_ABORT) && !is_known("user abort"));
    }

    #[test]
    fn the_schema_lists_exactly_these_reasons() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../docs/schema/run.v1.schema.json")).unwrap();
        let listed: Vec<&str> = schema["properties"]["invalid_reason"]["enum"]
            .as_array()
            .expect("invalid_reason has an enum")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        let mut expected: Vec<&str> = ALL.iter().map(|(r, _)| *r).collect();
        let mut got = listed.clone();
        expected.sort_unstable();
        got.sort_unstable();
        assert_eq!(got, expected);
        assert!(schema["properties"]["invalid_reason"]["enum"].as_array().unwrap().contains(&serde_json::Value::Null));
    }

    #[test]
    fn the_readme_table_lists_exactly_these_reasons() {
        let readme = include_str!("../../../README.md");
        let start = readme.find("### When a run is INVALID").expect("README section");
        let table: Vec<&str> = readme[start..]
            .lines()
            .skip_while(|l| !l.starts_with("| `"))
            .take_while(|l| l.starts_with('|'))
            .collect();
        let mut listed: Vec<&str> = table
            .iter()
            .filter_map(|l| l.split('`').nth(1))
            .collect();
        let mut expected: Vec<&str> = ALL.iter().map(|(r, _)| *r).collect();
        listed.sort_unstable();
        expected.sort_unstable();
        assert_eq!(listed, expected, "one README row per reason, the reason first");
    }
}
