#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(data) else {
        return;
    };
    for event in ["push", "pull_request", "issues", "issue_comment", "ping", ""] {
        if let Some(ev) = nyokot::github::parse_event(event, &payload) {
            assert!(ev.repo_id != 0);
            assert!(!ev.repo_full_name.is_empty());
            assert!(!ev.kind.is_empty());
        }
    }
});
