#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 {
        return;
    }
    let sl = data[0] as usize % (data.len() - 1);
    let rest = &data[1..];
    let (secret, rest) = rest.split_at(sl);
    let bl = rest[0] as usize % rest.len().max(1);
    let (body, header) = rest.split_at(bl.min(rest.len()));
    let header = String::from_utf8_lossy(header);
    let ok = nyokot::github::verify_signature(secret, body, &header);
    if !header.starts_with("sha256=") {
        assert!(!ok);
    }
});
