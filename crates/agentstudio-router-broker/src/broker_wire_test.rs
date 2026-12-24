use super::*;
fn parity<T: DeserializeOwned + Serialize>(golden: &[u8]) {
    let frame: T = serde_json::from_slice(golden).unwrap();
    let mut bytes = serde_json::to_vec(&frame).unwrap();
    bytes.push(b'\n');
    assert_eq!(bytes, golden);
    let mut object: serde_json::Value = serde_json::from_slice(golden).unwrap();
    object["extra"] = true.into();
    assert!(serde_json::from_value::<T>(object).is_err());
}
#[test]
fn exact_cross_repository_vectors() {
    parity::<MintBearerRequest>(include_bytes!("../tests/golden/seam1-mint.json"));
    parity::<AuthorityBrokerFrame>(include_bytes!("../tests/golden/seam2a-authority.json"));
    parity::<PeerDirectoryBrokerEvent>(include_bytes!("../tests/golden/seam2b-directory.json"));
    parity::<WorkspaceBindingBrokerEvent>(include_bytes!("../tests/golden/seam3a-bindings.json"));
    parity::<BrokerOpeningRequest>(include_bytes!(
        "../tests/golden/seam4a-describe-enrollment.json"
    ));
    parity::<LocalEnrollmentReply>(include_bytes!("../tests/golden/seam4b-described.json"));
    parity::<LocalEnrollmentReply>(include_bytes!(
        "../tests/golden/seam4b-described-without-central.json"
    ));
    parity::<LocalEnrollmentReply>(include_bytes!("../tests/golden/seam4b-refused.json"));
}
#[tokio::test]
async fn invalid_lengths_end_the_frame_before_reading_the_payload() {
    for size in [0_u32, 65537, u32::MAX] {
        let prefix = size.to_be_bytes();
        let error = read_control::<String>(&mut prefix.as_slice())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
