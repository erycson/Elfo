//! Guest network interfaces: getifaddrs, NETLINK_ROUTE and the SIOCGIF* ioctls.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn network_interfaces() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")]] {
        let out = run_loader(&fixture("musl/network_if"), &[], env);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FAILED") && text.contains("netlink_links ok"),
            "{}",
            describe(&out)
        );
    }
}
