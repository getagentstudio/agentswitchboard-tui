use super::*;
#[test]
fn fixed_proof_is_bound_to_the_exact_loopback_address() {
    let machine = Uuid::parse_str("01938a3e-7c2d-7a11-8b22-334455667741").unwrap();
    let address = "127.0.0.1:41234".parse().unwrap();
    let public = include_bytes!("../tests/golden/pop-public.bin");
    let proof = include_bytes!("../tests/golden/pop-signature.bin");
    assert_eq!(
        transcript(machine, address, &[8; 32], public),
        include_bytes!("../tests/golden/pop-transcript.bin").as_slice()
    );
    assert!(verify(machine, address, &[8; 32], public, proof));
    assert!(!verify(
        machine,
        "127.0.0.1:41235".parse().unwrap(),
        &[8; 32],
        public,
        proof
    ));
}
