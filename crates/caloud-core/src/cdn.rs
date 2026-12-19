//! Info: (20261219 - Luphia) CDN 代理位址判斷（FR-DOM-16）：萬用字元 DNS 開著 Cloudflare 代理時，查到的是 Cloudflare 的位址而不是平臺的位址，
//! Info: (20261219 - Luphia) 介面據此提示改成 DNS only。網段取自 <https://www.cloudflare.com/ips/>。
use std::net::IpAddr;

const CLOUDFLARE_V4: &[(&str, u8)] = &[
    ("103.21.244.0", 22),
    ("103.22.200.0", 22),
    ("103.31.4.0", 22),
    ("104.16.0.0", 13),
    ("104.24.0.0", 14),
    ("108.162.192.0", 18),
    ("131.0.72.0", 22),
    ("141.101.64.0", 18),
    ("162.158.0.0", 15),
    ("172.64.0.0", 13),
    ("173.245.48.0", 20),
    ("188.114.96.0", 20),
    ("190.93.240.0", 20),
    ("197.234.240.0", 22),
    ("198.41.128.0", 17),
];

const CLOUDFLARE_V6: &[(&str, u8)] = &[
    ("2400:cb00::", 32),
    ("2606:4700::", 32),
    ("2803:f800::", 32),
    ("2405:b500::", 32),
    ("2405:8100::", 32),
    ("2a06:98c0::", 29),
    ("2c0f:f248::", 32),
];

fn in_net(ip: IpAddr, net: &str, len: u8) -> bool {
    match (ip, net.parse::<IpAddr>()) {
        (IpAddr::V4(a), Ok(IpAddr::V4(n))) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(len)).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), Ok(IpAddr::V6(n))) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(len)).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// Info: (20261219 - Luphia) 位址屬於 Cloudflare 代理網段
pub fn is_cloudflare(addr: &str) -> bool {
    let Ok(ip) = addr.trim().parse::<IpAddr>() else { return false };
    let nets = if ip.is_ipv4() { CLOUDFLARE_V4 } else { CLOUDFLARE_V6 };
    nets.iter().any(|(n, l)| in_net(ip, n, *l))
}

#[cfg(test)]
mod tests {
    use super::is_cloudflare;

    #[test]
    fn cloudflare_ranges() {
        assert!(is_cloudflare("104.21.84.142"));
        assert!(is_cloudflare("172.67.193.207"));
        assert!(is_cloudflare("2606:4700:3030::6815:548e"));
        assert!(!is_cloudflare("57.182.212.18"));
        assert!(!is_cloudflare("203.0.113.10"));
        assert!(!is_cloudflare("2001:db8::1"));
        assert!(!is_cloudflare("not-an-ip"));
    }
}
