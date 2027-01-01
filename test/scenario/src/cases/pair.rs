use crate::harness::{Hub, Options, PASSWORD};

#[test]
fn bad_code_password_or_fingerprint_is_rejected() {
    let hub = Hub::start();
    // The user must exist before a wrong password means anything.
    let _alice = hub.client("alice", "~/sync");
    let fingerprint = hub.fingerprint();
    for (what, code, password, print) in [
        ("pair code", "000000", PASSWORD, fingerprint.as_str()),
        ("password", "424242", "wrong-password", fingerprint.as_str()),
        ("fingerprint", "424242", PASSWORD, "00"),
    ] {
        let intruder = hub.unpaired("intruder", "~/sync", &Options::default());
        assert!(
            hub.pair(&intruder, code, password, print).is_err(),
            "wrong {what} was accepted"
        );
    }
}
