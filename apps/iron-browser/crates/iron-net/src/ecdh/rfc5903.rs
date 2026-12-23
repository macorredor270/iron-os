//! RFC 5903 section 8.1 (256-bit random ECP group), extracted from the text.

use super::*;
use crate::{hex, unhex};

const I: &str = "\
c88f01f510d9ac3f70a292daa2316de544e9aab8afe84049c62a9c57862d1433";
const GIX: &str = "\
dad0b65394221cf9b051e1feca5787d098dfe637fc90b9ef945d0c3772581180";
const GIY: &str = "\
5271a0461cdb8252d61f1c456fa3e59ab1f45b33accf5f58389e0577b8990bb3";
const R: &str = "\
c6ef9c5d78ae012a011164acb397ce2088685d8f06bf9be0b283ab46476bee53";
const GRX: &str = "\
d12dfb5289c8d4f81208b70270398c342296970a0bccb74c736fc7554494bf63";
const GRY: &str = "\
56fbf3ca366cc23e8157854c13c58d6aac23f046ada30f8353e74f33039872ab";
const GIRX: &str = "\
d6840f6b42f6edafd13116e0e12565202fef8e9ece7dce03812464d04b9442de";

#[test]
fn rfc5903_exchange() {
    for (private, x, y, peer_x, peer_y) in [(I, GIX, GIY, GRX, GRY), (R, GRX, GRY, GIX, GIY)] {
        let private = unhex(private);
        let public = public_key(Curve::P256, &private).unwrap();
        assert_eq!(hex(&public), alloc::format!("04{x}{y}"));
        let peer = unhex(&alloc::format!("04{peer_x}{peer_y}"));
        let secret = shared(Curve::P256, &private, &peer).unwrap();
        assert_eq!(hex(&secret), GIRX);
    }
}

#[test]
fn invalid_peers_are_rejected() {
    let private = unhex(I);
    let mut peer = unhex(&alloc::format!("04{GRX}{GRY}"));
    assert!(shared(Curve::P256, &private, &peer[..64]).is_none());
    peer[64] ^= 1; // off the curve
    assert!(shared(Curve::P256, &private, &peer).is_none());
    assert!(shared(Curve::P256, &private, &[0]).is_none()); // infinity
    assert!(public_key(Curve::P256, &[0; 32]).is_none());
}
