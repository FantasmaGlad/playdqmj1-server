#![no_main]

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::api::matches_tag;

const TAG: &[u8] = b"\"0123456789abcdef0123456789abcdef\"";

fuzz_target!(|data: &[u8]| {
    let matched = matches_tag(data, TAG);
    if matched && data.trim_ascii() != b"*" {
        assert!(data.windows(TAG.len()).any(|part| part == TAG));
        let extended = [data, b", \"other\""].concat();
        assert!(matches_tag(&extended, TAG));
        let unterminated = [data, b", \"other"].concat();
        assert!(!matches_tag(&unterminated, TAG));
    }
});
