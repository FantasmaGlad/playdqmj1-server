use std::net::{IpAddr, Ipv6Addr};
use std::ops::RangeInclusive;

use axum::http::HeaderMap;

const CLIENT_PREFIX: u128 = u128::MAX << 64;
const SITE_PREFIX: u128 = u128::MAX << 80;
const MAX_ADDRESS_LEN: usize = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidClientIp;

pub(crate) fn is_unicast(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified() && !ip.is_multicast() && !matches!(ip, IpAddr::V4(v4) if v4.is_broadcast())
}

pub fn quota_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & CLIENT_PREFIX)),
        v4 @ IpAddr::V4(_) => v4,
    }
}

pub(crate) fn site_of(client: IpAddr) -> Option<RangeInclusive<IpAddr>> {
    let IpAddr::V6(v6) = client else {
        return None;
    };
    let first = v6.to_bits() & SITE_PREFIX;
    let bound = |bits| IpAddr::V6(Ipv6Addr::from_bits(bits));
    Some(bound(first)..=bound(first | !SITE_PREFIX))
}

pub fn client_ip(
    peer: IpAddr,
    trusted_proxy: Option<IpAddr>,
    headers: &HeaderMap,
) -> Result<IpAddr, InvalidClientIp> {
    let peer = peer.to_canonical();
    if trusted_proxy.map(|ip| ip.to_canonical()) != Some(peer) {
        return Ok(peer);
    }
    let mut values = headers.get_all("x-real-ip").iter();
    let value = values.next().ok_or(InvalidClientIp)?;
    if values.next().is_some() {
        return Err(InvalidClientIp);
    }
    forwarded_ip(value.as_bytes())
}

pub fn forwarded_ip(value: &[u8]) -> Result<IpAddr, InvalidClientIp> {
    if value.len() > MAX_ADDRESS_LEN {
        return Err(InvalidClientIp);
    }
    let ip: IpAddr = std::str::from_utf8(value)
        .map_err(|_| InvalidClientIp)?
        .parse()
        .map_err(|_| InvalidClientIp)?;
    let ip = ip.to_canonical();
    if is_unicast(ip) {
        Ok(ip)
    } else {
        Err(InvalidClientIp)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use axum::http::HeaderValue;

    use super::*;

    const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

    #[test]
    fn direct_connections_ignore_forwarding_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("192.0.2.1"));
        assert_eq!(client_ip(LOCAL, None, &headers), Ok(LOCAL));
        headers.append("x-real-ip", HeaderValue::from_static("192.0.2.2"));
        assert_eq!(client_ip(REMOTE, Some(LOCAL), &headers), Ok(REMOTE));
    }

    #[test]
    fn trusted_proxy_requires_one_valid_address() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("192.0.2.1"));
        let resolve = |headers: &HeaderMap| client_ip(LOCAL, Some(LOCAL), headers);
        assert_eq!(resolve(&headers), Err(InvalidClientIp));
        for invalid in [
            "",
            " ",
            "bad",
            "::",
            "0.0.0.0",
            "ff00::1",
            "::ffff:255.255.255.255",
            "1234567890123456789012345678901234567890123456",
            "192.0.2.1:80",
            "192.0.2.1, 192.0.2.2",
            "2001:db8::1%1",
            "192.0.2.1 ",
        ] {
            headers.insert("x-real-ip", HeaderValue::from_static(invalid));
            assert_eq!(resolve(&headers), Err(InvalidClientIp), "{invalid}");
        }
        headers.insert("x-real-ip", HeaderValue::from_static("192.0.2.1"));
        assert_eq!(resolve(&headers), Ok(REMOTE));
        headers.append("x-real-ip", HeaderValue::from_static("192.0.2.1"));
        assert_eq!(resolve(&headers), Err(InvalidClientIp));
    }

    #[test]
    fn mapped_ipv4_and_native_ipv6_addresses_share_the_same_resolution_path()
    -> Result<(), std::net::AddrParseError> {
        let mut headers = HeaderMap::new();
        let mapped = "::ffff:127.0.0.1".parse()?;
        assert_eq!(client_ip(mapped, None, &headers), Ok(LOCAL));
        headers.insert("x-real-ip", HeaderValue::from_static("::ffff:192.0.2.1"));
        assert_eq!(client_ip(mapped, Some(LOCAL), &headers), Ok(REMOTE));
        headers.insert("x-real-ip", HeaderValue::from_static("2001:db8::1"));
        assert_eq!(
            client_ip(LOCAL, Some(mapped), &headers),
            Ok("2001:db8::1".parse()?)
        );
        Ok(())
    }
    #[test]
    fn ipv6_clients_are_identified_by_their_64_bit_prefix() -> Result<(), std::net::AddrParseError>
    {
        let key = |raw: &str| raw.parse().map(quota_key);
        assert_eq!(key("2001:db8:0:1::1")?, key("2001:db8:0:1:ffff::2")?);
        assert_ne!(key("2001:db8:0:1::1")?, key("2001:db8:0:2::1")?);
        assert_eq!(key("::ffff:192.0.2.1")?, REMOTE);
        assert_ne!(key("192.0.2.1")?, key("192.0.2.2")?);
        Ok(())
    }

    #[test]
    fn a_site_holds_the_65536_networks_of_its_48_bit_prefix() -> Result<(), std::net::AddrParseError>
    {
        let site = site_of("2001:db8:1:1234::".parse()?);
        let holds = |raw: &str| -> Result<bool, std::net::AddrParseError> {
            let network: IpAddr = raw.parse()?;
            Ok(site.as_ref().is_some_and(|site| site.contains(&network)))
        };
        for inside in ["2001:db8:1::", "2001:db8:1:ffff::"] {
            assert!(holds(inside)?, "{inside}");
        }
        for outside in ["2001:db8:0:ffff::", "2001:db8:2::", "192.0.2.1"] {
            assert!(!holds(outside)?, "{outside}");
        }
        assert!(site_of(REMOTE).is_none());
        Ok(())
    }
}
