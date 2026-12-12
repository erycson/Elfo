//! Interfaces de rede do convidado: getifaddrs, NETLINK_ROUTE e os ioctls SIOCGIF*.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn network_interfaces() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")]] {
        let out = run_loader(&fixture("musl/network_if"), &[], env);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FALHOU") && text.contains("netlink_links ok"),
            "{}",
            describe(&out)
        );
    }
}
