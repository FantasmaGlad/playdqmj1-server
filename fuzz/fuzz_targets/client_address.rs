#![no_main]

use libfuzzer_sys::fuzz_target;
use playdqmj1_server::net::peer::{forwarded_ip, quota_key};

fuzz_target!(|data: &[u8]| {
    if let Ok(ip) = forwarded_ip(data) {
        assert!(data.len() <= 45);
        assert_eq!(ip, ip.to_canonical());
        assert!(!ip.is_unspecified() && !ip.is_multicast());
        assert_eq!(forwarded_ip(ip.to_string().as_bytes()), Ok(ip));
        let key = quota_key(ip);
        assert_eq!(key, quota_key(key));
        assert_eq!(key.is_ipv4(), ip.is_ipv4());
    }
});
