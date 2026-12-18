#![no_main]

use libfuzzer_sys::fuzz_target;
use nyokot::commands::{parse, Command};
use nyokot::umf::EVENT_KINDS;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let prefixes = vec!["/".to_string(), "!".to_string(), "?".to_string()];
    if let Some(Ok(Command::Connect(args))) = parse(&prefixes, text) {
        assert!(!(args.all_repos && !args.repos.is_empty()));
        assert!(!args.kinds.is_empty());
        assert!(args.kinds.iter().all(|k| EVENT_KINDS.contains(&k.as_str())));
    }
    let _ = nyokot::commands::help_text("/");
});
