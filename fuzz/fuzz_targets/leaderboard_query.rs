#![no_main]

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::api::Query;

fuzz_target!(|raw: &str| {
    if Query::parse(raw).is_some() {
        assert!(raw.len() <= 64);
        assert_eq!(raw.matches("league=").count(), 1);
        assert!(Query::parse(&format!("{raw}&league=vanilla")).is_none());
        assert!(Query::parse(&format!("{raw}&")).is_none());
    }
});
