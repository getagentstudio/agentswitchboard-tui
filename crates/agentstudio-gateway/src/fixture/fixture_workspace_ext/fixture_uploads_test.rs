use super::*;
use crate::fixture::fixture_session_source::fixture_target;

#[test]
fn the_advertised_limit_counts_decoded_bytes_including_the_last_padded_block() {
    for bytes in [
        MAX_ATTACHMENT_BYTES,
        MAX_ATTACHMENT_BYTES + 1,
        MAX_ATTACHMENT_BYTES + 3,
    ] {
        let mut uploads = Uploads::default();
        let target = fixture_target();
        let id = "01938a3e-7c2d-7a11-8b22-334455667742";
        let encoded_len = bytes.div_ceil(3) * 4;
        let padding = (3 - bytes % 3) % 3;
        let mut body = "A".repeat(usize::try_from(encoded_len - padding).unwrap());
        body.push_str(&"=".repeat(usize::try_from(padding).unwrap()));
        let start = uploads.answer(
            Tool::SessionAttachmentBegin {
                target: target.clone(),
                request_id: id.into(),
                expires_at_ms: 1000,
                encoded_len,
                sha256_hex: crate::session::command_requests::sha256_hex(body.as_bytes()),
                media_type: "image/png".into(),
                name: "size.png".into(),
            },
            1,
        );
        if bytes > MAX_ATTACHMENT_BYTES + 1 {
            assert!(matches!(start, Err(SessionSourceError::Denied)));
            continue;
        }
        start.unwrap();
        let mut offset = 0;
        for piece in body
            .as_bytes()
            .chunks(agentstudio_gateway_contract::session_commands_ext_wire::ATTACHMENT_PIECE_BYTES)
        {
            uploads
                .answer(
                    Tool::SessionAttachmentAppend {
                        target: target.clone(),
                        stage_id: id.into(),
                        offset,
                        piece: String::from_utf8(piece.to_vec()).unwrap(),
                    },
                    2,
                )
                .unwrap();
            offset += u64::try_from(piece.len()).unwrap();
        }
        let finished = uploads.answer(
            Tool::SessionAttachmentFinalize {
                target,
                stage_id: id.into(),
            },
            3,
        );
        if bytes == MAX_ATTACHMENT_BYTES {
            assert_eq!(finished.unwrap()["bytes"], bytes);
        } else {
            assert!(matches!(finished, Err(SessionSourceError::Denied)));
        }
    }
}
