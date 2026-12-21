use std::net::IpAddr;

use axum::http::HeaderMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidClientIp;

pub(crate) fn is_unicast(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified() && !ip.is_multicast() && !matches!(ip, IpAddr::V4(v4) if v4.is_broadcast())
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
    if values.next().is_some() || value.as_bytes().len() > 45 {
        return Err(InvalidClientIp);
    }
    let ip: IpAddr = value
        .to_str()
        .map_err(|_| InvalidClientIp)?
        .parse()
        .map_err(|_| InvalidClientIp)?;
    let ip = ip.to_canonical();
    if !is_unicast(ip) {
        return Err(InvalidClientIp);
    }
    Ok(ip)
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
}
