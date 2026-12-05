use ed25519_dalek::{Signature, VerifyingKey};

#[derive(Debug, thiserror::Error)]
pub(super) enum AdvertError {
    #[error("packet too short")]
    PacketTooShort,
    #[error("not an advert")]
    NotAdvert,
    #[error("missing path length")]
    MissingPathLength,
    #[error("path overflow")]
    PathOverflow,
    #[error("invalid path length")]
    InvalidPathLength,
    #[error("advert too short")]
    AdvertTooShort,
    #[error(transparent)]
    InvalidPublicKey(#[from] ed25519_dalek::SignatureError),
    #[error("unverified advert")]
    UnverifiedAdvert,
    #[error("missing latitude")]
    MissingLatitude,
    #[error("missing longitude")]
    MissingLongitude,
}

#[derive(Debug)]
pub(super) struct ParsedAdvert {
    pub(super) public_key: String,
    pub(super) timestamp: u32,
    pub(super) uploadable_type: bool,
}

pub(super) fn is_advert_packet(packet: &[u8]) -> bool {
    packet
        .first()
        .is_some_and(|header| (header >> 2) & 0x0f == 4)
}

pub(super) fn parse_verified_advert(packet: &[u8]) -> Result<ParsedAdvert, AdvertError> {
    if packet.len() < 2 {
        return Err(AdvertError::PacketTooShort);
    }
    let header = packet[0];
    if (header >> 2) & 0x0f != 4 {
        return Err(AdvertError::NotAdvert);
    }
    let mut offset = 1;
    if matches!(header & 0x03, 0 | 3) {
        offset += 4;
    }
    let path_len = *packet.get(offset).ok_or(AdvertError::MissingPathLength)?;
    offset += 1;
    let path_bytes = (usize::from(path_len >> 6) + 1) * usize::from(path_len & 63);
    offset = offset
        .checked_add(path_bytes)
        .ok_or(AdvertError::PathOverflow)?;
    let payload = packet.get(offset..).ok_or(AdvertError::InvalidPathLength)?;
    if payload.len() < 101 {
        return Err(AdvertError::AdvertTooShort);
    }
    let public_key_bytes: [u8; 32] = payload[..32].try_into().unwrap();
    let timestamp = u32::from_le_bytes(payload[32..36].try_into().unwrap());
    let signature: [u8; 64] = payload[36..100].try_into().unwrap();
    let app_data = &payload[100..];

    let key = VerifyingKey::from_bytes(&public_key_bytes)?;
    let mut signed = Vec::with_capacity(36 + app_data.len());
    signed.extend_from_slice(&public_key_bytes);
    signed.extend_from_slice(&timestamp.to_le_bytes());
    signed.extend_from_slice(app_data);
    key.verify_strict(&signed, &Signature::from_bytes(&signature))
        .map_err(|_| AdvertError::UnverifiedAdvert)?;

    let flags = app_data[0];
    // Preserve the existing coordinate-length checks even though the upload
    // sends the verified original packet rather than decoded metadata.
    if flags & 0x10 != 0 {
        app_data.get(1..5).ok_or(AdvertError::MissingLatitude)?;
        app_data.get(5..9).ok_or(AdvertError::MissingLongitude)?;
    }
    Ok(ParsedAdvert {
        public_key: hex::encode(public_key_bytes),
        timestamp,
        uploadable_type: matches!(flags & 0x0f, 2..=4),
    })
}

#[cfg(test)]
pub(super) fn signed_test_packet(timestamp: u32) -> (Vec<u8>, String) {
    signed_test_packet_with_data(timestamp, &[0x02])
}

#[cfg(test)]
fn signed_test_packet_with_data(timestamp: u32, app_data: &[u8]) -> (Vec<u8>, String) {
    use ed25519_dalek::{Signer, SigningKey};
    let signing = SigningKey::from_bytes(&[11; 32]);
    let public = signing.verifying_key().to_bytes();
    let mut signed = Vec::with_capacity(36 + app_data.len());
    signed.extend_from_slice(&public);
    signed.extend_from_slice(&timestamp.to_le_bytes());
    signed.extend_from_slice(app_data);
    let signature = signing.sign(&signed);
    let mut packet = vec![0x10, 0, 0, 0, 0, 0];
    packet.extend_from_slice(&public);
    packet.extend_from_slice(&timestamp.to_le_bytes());
    packet.extend_from_slice(&signature.to_bytes());
    packet.extend_from_slice(app_data);
    (packet, hex::encode(public))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advert_signature_is_verified_once_during_parsing() {
        let (packet, key) = signed_test_packet(100);
        let advert = parse_verified_advert(&packet).unwrap();
        assert_eq!(advert.public_key, key);
        assert!(advert.uploadable_type);

        let mut invalid = packet;
        invalid[50] ^= 1;
        assert!(matches!(
            parse_verified_advert(&invalid),
            Err(AdvertError::UnverifiedAdvert)
        ));
    }

    #[test]
    fn weak_ed25519_key_cannot_sign_an_advert() {
        let (mut packet, _) = signed_test_packet(100);
        packet[6..38].fill(0);
        packet[6] = 1;
        packet[42..106].fill(0);
        packet[42] = 1;
        assert!(matches!(
            parse_verified_advert(&packet),
            Err(AdvertError::UnverifiedAdvert)
        ));
    }

    #[test]
    fn uploadable_types_and_coordinate_length_checks_are_preserved() {
        for kind in 0..=15 {
            let (packet, _) = signed_test_packet_with_data(100, &[kind]);
            assert_eq!(
                parse_verified_advert(&packet).unwrap().uploadable_type,
                matches!(kind, 2..=4)
            );
        }
        let (packet, _) = signed_test_packet_with_data(100, &[0x12]);
        assert!(matches!(
            parse_verified_advert(&packet),
            Err(AdvertError::MissingLatitude)
        ));
        let (packet, _) = signed_test_packet_with_data(100, &[0x12, 0, 0, 0, 0]);
        assert!(matches!(
            parse_verified_advert(&packet),
            Err(AdvertError::MissingLongitude)
        ));
        let (packet, _) = signed_test_packet_with_data(100, &[0x12, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(parse_verified_advert(&packet).unwrap().uploadable_type);
    }

    #[test]
    fn malformed_adverts_keep_specific_error_classes() {
        assert!(matches!(
            parse_verified_advert(&[]),
            Err(AdvertError::PacketTooShort)
        ));
        assert!(matches!(
            parse_verified_advert(&[0, 0]),
            Err(AdvertError::NotAdvert)
        ));
        assert!(matches!(
            parse_verified_advert(&[0x10, 0, 0, 0, 0]),
            Err(AdvertError::MissingPathLength)
        ));
    }
}
