//! Interfaces de rede do convidado: getifaddrs, NETLINK_ROUTE e os ioctls SIOCGIF*.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn interfaces_de_rede() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")]] {
        let out = run_loader(&fixture("musl/rede_if"), &[], env);
        let texto = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !texto.contains("FALHOU") && texto.contains("netlink_links ok"),
            "{}",
            describe(&out)
        );
    }
}
