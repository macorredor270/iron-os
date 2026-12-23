//! Published values of RFC 8448, sections 4 (PSK binder) and 5
//! (HelloRetryRequest), extracted mechanically from the RFC text.

use super::*;
use crate::ec::Curve;
use crate::{hex, unhex};

const PSK: &str = "\
4ecd0eb6ec3b4d87f5d6028f922ca4c5851a277fd41311c9e62d2c9492e1c4f3";
const EARLY: &str = "\
9b2188e9b2fc6d64d71dc329900e20bb41915000f678aa839cbb797cb7d8332c";
const PREFIX: &str = "\
010001fc03031bc3ceb6bbe39cff938355b5a50adb6db21b7a6af649d7b4bc419d7876487d9500000613011303130201\
0001cd0000000b0009000006736572766572ff01000100000a00140012001d0017001800190100010101020103010400\
3300260024001d0020e4ffb68ac05f8d96c99da26698346c6be16482badddafe051a66b4f18d668f0b002a0000002b00\
03020304000d0020001e040305030603020308040805080604010501060102010402050206020202002d00020101001c\
000240010015005700000000000000000000000000000000000000000000000000000000000000000000000000000000\
000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
2900dd00b800b22c035d829359ee5ff7af4ec900000000262a6494dc486d2c8a34cb33fa90bf1b0070ad3c498883c936\
7c09a2be785abc55cd226097a3a982117283f82a03a143efd3ff5dd36d64e861be7fd61d2827db279cce145077d454a3\
664d4e6da4d29ee03725a6a4dafcd0fc67d2aea70529513e3da2677fa5906c5b3f7d8f92f228bda40dda721470f9fbf2\
97b5aea617646fac5c03272e970727c621a79141ef5f7de6505e5bfbc388e93343694093934ae4d357fad6aacb";
const BINDER_HASH: &str = "\
63224b2e4573f2d3454ca84b9d009a04f6be9e05711a8396473aefa01e924a14";
const FINISHED_KEY: &str = "\
5588673e72cb59c87d220caffe94f2dea9a3b1609f7d50e90a48227db9ed7eaa";
const BINDER: &str = "\
3add4fb2d8fdf822a0ca3cf7678ef5e88dae990141c5924d57bb6fa31b9e5f9d";
const HRR_CH1: &str = "\
010000b00303b0b1c5a5aa37c5919f2ed1d5c6fff7fcb7849716945a2b8cee9258a346677b6f00000613011303130201\
0000810000000b0009000006736572766572ff01000100000a00080006001d00170018003300260024001d0020e8e8e3\
f3b93a25ed97a14a7dcacb8a272c6288e585c6484d05262fcad062ad1f002b0003020304000d0020001e040305030603\
020308040805080604010501060102010402050206020202002d00020101001c00024001";
const HRR: &str = "\
020000ac0303cf21ad74e59a6111be1d8c021e65b891c2a211167abb8c5e079e09e2c8a8339c00130100008400330002\
0017002c0074007271dcd04bb88bc3189119398a00000000eefafc76c146b823b096f8aacad365dd0030953f4edf6256\
36e5f21bb2e23fcc654b1b5b40318d10d137abcbb87574e36e8a1f025f7dfa5d6e50781b5eda4aa15b0c8be778257d16\
aa3030e9e7841dd9e4c0342267e8ca0caf571fb2b7cff0f934b0002b00020304";
const HRR_CH2: &str = "\
010001fc0303b0b1c5a5aa37c5919f2ed1d5c6fff7fcb7849716945a2b8cee9258a346677b6f00000613011303130201\
0001cd0000000b0009000006736572766572ff01000100000a00080006001d001700180033004700450017004104a6da\
7392ec591e17abfd535964b99894d13befb221b3def2ebe3830eac8f0151812677c4d6d2237e85cf01d6910cfb83954e\
76ba7352830534159897e8065780002b0003020304000d0020001e040305030603020308040805080604010501060102\
010402050206020202002c0074007271dcd04bb88bc3189119398a00000000eefafc76c146b823b096f8aacad365dd00\
30953f4edf625636e5f21bb2e23fcc654b1b5b40318d10d137abcbb87574e36e8a1f025f7dfa5d6e50781b5eda4aa15b\
0c8be778257d16aa3030e9e7841dd9e4c0342267e8ca0caf571fb2b7cff0f934b0002d00020101001c00024001001500\
af0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000000000000000";
const HRR_SH: &str = "\
020000770303bb341d847fd789c47c387172dc0c9bf147fccacb5043d86ca4c598d3ff571b9800130100004f00330045\
0017004104583e054b7a66672ae020ad9d2686fcc85b5ad41a134a0f03ee72b893052bd85b4c8de6776f5b04ac07d835\
40eab3e3d9c547bc6528c4317d294686093a6cad7d002b00020304";
const HRR_HASH: &str = "\
8aa8e828ec2f8a884fec95a3139de01c15a3daa7ff5bfc3f4bfcc21b438d7bf8";

#[test]
fn resumption_binder_key_schedule() {
    let h = HashAlg::Sha256;
    let early = extract(h, &[], &unhex(PSK));
    assert_eq!(hex(&early), EARLY);
    assert_eq!(hex(&h.digest(&unhex(PREFIX))), BINDER_HASH);
    let key = derive_secret(h, &early, "res binder", &[]);
    let finished = expand_label(h, &key, "finished", &[], 32);
    assert_eq!(hex(&finished), FINISHED_KEY);
    assert_eq!(hex(&mac(h, &finished, &unhex(BINDER_HASH))), BINDER);
}

#[test]
fn hello_retry_transcript() {
    let h = HashAlg::Sha256;
    let mut transcript = message_hash(h, &unhex(HRR_CH1));
    for m in [HRR, HRR_CH2, HRR_SH] {
        transcript.extend_from_slice(&unhex(m));
    }
    assert_eq!(hex(&h.digest(&transcript)), HRR_HASH);
}

const P_PRIVATE: &str = "\
ab5473467e19346ceb0a0414e41da21d4d2445bc3025afe97c4e8dc8d513da39";
const P_PUBLIC: &str = "\
04a6da7392ec591e17abfd535964b99894d13befb221b3def2ebe3830eac8f0151812677c4d6d2237e85cf01d6910cfb\
83954e76ba7352830534159897e8065780";
const S_PUBLIC: &str = "\
04583e054b7a66672ae020ad9d2686fcc85b5ad41a134a0f03ee72b893052bd85b4c8de6776f5b04ac07d83540eab3e3\
d9c547bc6528c4317d294686093a6cad7d";
const ECDHE: &str = "\
c142ce13ca11b5c2233652e63ad3d97844f1621fbfb9de69d547dc8fedeabeb4";
const HS_SECRET: &str = "\
ce022e5e6e81e50736d773f2d3adfce8220d049bf510f0dbfac927ef4243b148";
const SALT: &str = "\
6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba";
const C_HS: &str = "\
158aa7ab8855073582b41d674b4055cabcc534728f659314861b4e08e2011566";

/// The rest of the trace: P-256 key pair, shared secret and schedule.
#[test]
fn hello_retry_p256_exchange() {
    assert!(matches!(
        parse_hrr(&unhex(HRR)),
        Ok((_, Some(0x0017), Some(_)))
    ));
    let private = unhex(P_PRIVATE);
    let public = crate::ecdh::public_key(Curve::P256, &private).unwrap();
    assert_eq!(hex(&public), P_PUBLIC);
    let shared = crate::ecdh::shared(Curve::P256, &private, &unhex(S_PUBLIC)).unwrap();
    assert_eq!(hex(&shared), ECDHE);
    let h = HashAlg::Sha256;
    let early = extract(h, &[], &[0; 32]);
    let salt = derive_secret(h, &early, "derived", &[]);
    assert_eq!(hex(&salt), SALT);
    let secret = extract(h, &salt, &shared);
    assert_eq!(hex(&secret), HS_SECRET);
    let mut transcript = message_hash(h, &unhex(HRR_CH1));
    for m in [HRR, HRR_CH2, HRR_SH] {
        transcript.extend_from_slice(&unhex(m));
    }
    let client = derive_secret(h, &secret, "c hs traffic", &transcript);
    assert_eq!(hex(&client), C_HS);
}

#[test]
fn hello_retry_with_only_a_cookie_is_accepted() {
    let mut body = vec![3, 3];
    body.extend_from_slice(&HRR_RANDOM);
    body.extend_from_slice(&[0, 0x13, 0x01, 0, 0, 13]);
    body.extend_from_slice(&[0, 43, 0, 2, 3, 4, 0, 44, 0, 3, 0, 1, 9]);
    let mut msg = vec![HS_SERVER_HELLO, 0, 0, body.len() as u8];
    msg.extend_from_slice(&body);
    assert!(matches!(parse_hrr(&msg), Ok((0x1301, None, Some(c))) if c == [0, 1, 9]));
}
