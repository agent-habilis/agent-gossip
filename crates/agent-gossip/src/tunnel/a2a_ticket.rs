//! The a2a bridge ticket — a bare `Base64Check` token carrying everything a
//! consumer needs to dial the exposer: the bearer secret, the mesh's discovery
//! config, and the exposer's address. Payload layout: `secret(32) ‖ flags(1) ‖
//! lookups ‖ address-json` (lookups is self-delimiting, so the address occupies
//! the remainder). Bit 0 of the flags byte marks a password-protected ticket.
//!
//! Wire: bare `Base64Check`(`version ‖ kind ‖ payload`) with a `SHA256d`
//! checksum. The `kind` byte marks this as an *a2a bridge* ticket so a
//! wrong-kind token (blob / invite) fails cleanly on decode.

use anyhow::{Context, Result, bail};
use habilis_network::iroh::EndpointAddr;
use habilis_network::net::{endpoint_addr_from_json, endpoint_addr_to_json};
use habilis_network::protocol::{LookupOpts, TicketSecret, base64check};
use habilis_network::util::consts::MAX_MESSAGE_SIZE;

use super::SECRET_LEN;

/// Framing version. Bumped only on a breaking framing change; an unknown
/// version is rejected on decode.
const VERSION: u8 = 1;
const _: () = assert!(
    VERSION < 4,
    "a version below 4 starts its text with `A`: a text that starts with `-` reads as a flag"
);

/// Ticket-kind discriminant, framed after [`VERSION`]. Distinct from blob (`1`)
/// and invite (`3`) tickets so a wrong-kind token is rejected on decode.
const KIND: u8 = 2;

/// The most bytes a ticket decodes to: one wire frame. A bigger ticket is refused before its
/// JSON is read.
const MAX_TICKET_BYTES: usize = MAX_MESSAGE_SIZE;

/// The most characters a ticket text can have: Base64 writes 4 characters for 3 bytes, so the
/// framed bytes of one frame (with their 4-byte checksum) fit in 1.4 times the cap.
const MAX_TICKET_TEXT: usize = MAX_TICKET_BYTES * 14 / 10;

/// Bit 0 of the flags byte: the password flag.
const PASSWORD_BIT: u8 = 0b0000_0001;

/// A decoded a2a bridge ticket.
pub(crate) struct A2aTicket {
    pub address: EndpointAddr,
    pub secret: TicketSecret,
    pub lookups: LookupOpts,
    /// Password-protected: the consumer must present the Argon2id stretch of
    /// the password (salted by `secret`) in the stream header instead of the
    /// raw secret, so the ticket — and any directory ad carrying it — no longer
    /// redeems alone.
    pub password: bool,
}

impl A2aTicket {
    /// Encode as a bare Base64 a2a bridge token.
    pub(crate) fn encode(&self) -> String {
        let mut payload = Vec::with_capacity(SECRET_LEN + 1 + 64);
        payload.extend_from_slice(self.secret.as_bytes());
        payload.push(if self.password { PASSWORD_BIT } else { 0 });
        self.lookups.encode_into(&mut payload);
        let addr_json = serde_json::to_vec(&endpoint_addr_to_json(&self.address))
            .expect("EndpointAddr JSON always serializes");
        payload.extend_from_slice(&addr_json);
        let mut framed = Vec::with_capacity(2 + payload.len());
        framed.push(VERSION);
        framed.push(KIND);
        framed.extend_from_slice(&payload);
        base64check::encode(&framed)
    }

    /// Decode a bare Base64 a2a ticket.
    ///
    /// # Errors
    /// Bad Base64 or checksum, the wrong ticket kind, a bad version, or a
    /// malformed payload.
    pub(crate) fn decode(ticket: &str) -> Result<Self> {
        let text = ticket.trim();
        if text.len() > MAX_TICKET_TEXT {
            bail!("a2a ticket text is larger than one frame");
        }
        let framed = base64check::decode(text, "a2a ticket")?;
        if framed.len() > MAX_TICKET_BYTES {
            bail!("a2a ticket is larger than one frame");
        }
        let version = *framed.first().context("ticket too short")?;
        if version != VERSION {
            bail!("unsupported a2a ticket version: {version}");
        }
        let kind = *framed.get(1).context("ticket too short")?;
        if kind != KIND {
            bail!("not an a2a ticket: wrong ticket kind");
        }
        let payload = &framed[2..];
        let secret = TicketSecret::from(<[u8; 32]>::try_from(
            payload.get(..SECRET_LEN).context("ticket too short")?,
        )?);
        let flags = *payload.get(SECRET_LEN).context("ticket missing flags")?;
        let password = flags & PASSWORD_BIT != 0;
        let mut position = SECRET_LEN + 1;
        let lookups = LookupOpts::decode_from(payload, &mut position)?;
        let addr_json = payload.get(position..).context("ticket missing address")?;
        let value: serde_json::Value =
            serde_json::from_slice(addr_json).context("invalid ticket address json")?;
        let (_id, address) = endpoint_addr_from_json(&value)?;
        Ok(Self {
            address,
            secret,
            lookups,
            password,
        })
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::net::endpoint_addr_to_json;
    use habilis_network::ops::blob;
    use habilis_network::ops::blob::{BlobDigest, BlobTicket};
    use habilis_network::protocol::{LookupOpts, TicketSecret, base64url};

    use super::{
        A2aTicket, KIND, MAX_TICKET_BYTES, MAX_TICKET_TEXT, SECRET_LEN, VERSION, base64check,
    };
    use crate::tunnel::tests as fixtures;

    /// A ticket whose address JSON carries `pad` bytes of an extra field, encoded the way
    /// [`A2aTicket::encode`] does.
    fn padded_ticket(pad: usize) -> String {
        let mut value = endpoint_addr_to_json(&fixtures::sample_addr(3));
        value["pad"] = serde_json::Value::String("x".repeat(pad));
        let mut framed = vec![VERSION, KIND];
        framed.extend_from_slice(&[9u8; SECRET_LEN]);
        framed.push(0);
        LookupOpts::public_preset().encode_into(&mut framed);
        framed.extend_from_slice(&serde_json::to_vec(&value).expect("json serializes"));
        base64check::encode(&framed)
    }

    /// The frame of the cap, in Base64, still fits the text cap.
    #[test]
    fn a_full_frame_fits_the_text_cap() {
        let densest = base64url::encode(vec![0xffu8; MAX_TICKET_BYTES + 4]);
        assert!(
            densest.len() <= MAX_TICKET_TEXT,
            "{} characters, the cap is {MAX_TICKET_TEXT}",
            densest.len()
        );
    }

    /// A text longer than a ticket can be is refused before its decode: a long text must cost
    /// nothing to refuse.
    #[test]
    fn a_text_past_the_cap_is_refused_before_decoding() {
        let text = "z".repeat(52_659);
        let started = std::time::Instant::now();
        assert!(
            A2aTicket::decode(&text).is_err(),
            "an oversized text is refused"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "refusing took {:?}",
            started.elapsed()
        );
    }

    /// A ticket is one frame at most: 10 times the cap is refused.
    #[test]
    fn a_ticket_past_the_cap_is_refused() {
        let ticket = padded_ticket(10 * MAX_TICKET_BYTES);
        assert!(
            A2aTicket::decode(&ticket).is_err(),
            "a ticket of 10 times the cap is refused"
        );
    }

    #[test]
    fn ticket_round_trips() {
        let address = fixtures::sample_addr(3);
        let ticket = A2aTicket {
            address: address.clone(),
            secret: TicketSecret::from([9u8; SECRET_LEN]),
            lookups: LookupOpts::public_preset(),
            password: false,
        };
        let encoded = ticket.encode();
        assert!(encoded.is_ascii(), "the ticket is plain ascii");
        let scheme_separator = "://";
        assert!(
            !encoded.contains(scheme_separator),
            "the ticket carries no url scheme"
        );
        let decoded =
            A2aTicket::decode(&encoded).expect("encode output is always text that decode accepts");
        assert_eq!(
            decoded.address.id, address.id,
            "the decoded address keeps the id"
        );
        assert_eq!(
            decoded.secret.as_bytes(),
            &[9u8; SECRET_LEN],
            "the decoded secret is the one encoded"
        );
        assert_eq!(
            decoded.lookups,
            LookupOpts::public_preset(),
            "the lookups travel in the ticket, or the consumer would search the wrong places"
        );
        assert!(
            !decoded.password,
            "a ticket without a password decodes with no password flag"
        );
    }

    #[test]
    fn password_flag_round_trips() {
        let ticket = A2aTicket {
            address: fixtures::sample_addr(11),
            secret: TicketSecret::from([9u8; SECRET_LEN]),
            lookups: LookupOpts::loopback(),
            password: true,
        };
        let decoded = A2aTicket::decode(&ticket.encode())
            .expect("encode output is always text that decode accepts");
        assert!(
            decoded.password,
            "a ticket with a password decodes with the password flag"
        );
    }

    #[test]
    fn rejects_a_mesh_token() {
        // A bare mesh id shares the Base64 shape but frames a different
        // payload, so it fails ticket decode on the checksum/kind check.
        let mesh = habilis_network::protocol::Mesh::try_new(
            habilis_network::protocol::Seed::new([1u8; 32]),
            habilis_network::protocol::MeshName::try_new("t")
                .expect("the test literal is a valid mesh name"),
            habilis_network::protocol::MeshConfig::loopback(),
        )
        .expect("a mesh without a secret")
        .to_string();
        assert!(
            A2aTicket::decode(&mesh).is_err(),
            "a mesh id is not a valid ticket"
        );
    }

    #[test]
    fn rejects_a_cross_kind_ticket() {
        // The blob ticket shares the bare Base64 shape but carries a different
        // kind byte, so it must not decode as an a2a ticket — and vice versa.
        let blob = BlobTicket::new(
            fixtures::sample_addr(3),
            TicketSecret::from([9u8; blob::SECRET_LEN]),
            BlobDigest::from([7u8; blob::HASH_LEN]),
            1_234_567,
            LookupOpts::public_preset(),
            false.into(),
        )
        .password(false);
        let a2a = A2aTicket {
            address: fixtures::sample_addr(4),
            secret: TicketSecret::from([9u8; SECRET_LEN]),
            lookups: LookupOpts::public_preset(),
            password: false,
        };
        assert!(
            A2aTicket::decode(&blob.encode()).is_err(),
            "the kinds use distinct byte domains, so a blob ticket cannot be replayed as another kind"
        );
        assert!(
            BlobTicket::decode(&a2a.encode()).is_err(),
            "the kinds use distinct byte domains, so an a2a ticket cannot be replayed as another kind"
        );
    }

    #[test]
    fn rejects_bad_checksum() {
        let ticket = A2aTicket {
            address: fixtures::sample_addr(5),
            secret: TicketSecret::from([1u8; SECRET_LEN]),
            lookups: LookupOpts::loopback(),
            password: false,
        };
        let mut encoded = ticket.encode();
        let last = encoded.pop().expect("the encoded ticket is not empty");
        encoded.push(if last == '1' { '2' } else { '1' });
        assert!(
            A2aTicket::decode(&encoded).is_err(),
            "a truncated ticket is rejected"
        );
    }
}

#[cfg(test)]
mod properties {
    use arbitrary::{Result, Unstructured};
    use habilis_network::protocol::{LookupOpts, TicketSecret};
    use habilis_network_property::Property;

    use super::{A2aTicket, KIND, VERSION, base64check};
    use crate::property_input;
    use crate::tunnel::tests as fixtures;

    fn ticket(input: &mut Unstructured<'_>) -> Result<A2aTicket> {
        let secret: [u8; 32] = input.arbitrary()?;
        Ok(A2aTicket {
            address: fixtures::sample_addr(input.arbitrary()?),
            secret: TicketSecret::from(secret),
            lookups: if input.arbitrary()? {
                LookupOpts::public_preset()
            } else {
                LookupOpts::loopback()
            },
            password: input.arbitrary()?,
        })
    }

    fn byte(input: &mut Unstructured<'_>) -> Result<u8> {
        input.arbitrary()
    }

    #[test]
    fn prop_a_ticket_survives_its_text_and_no_text_panics_the_decoder() {
        Property::new(4096).check(|input| {
            let original = ticket(input)?;
            let text = original.encode();
            let decoded = A2aTicket::decode(&text).expect("an encoded ticket decodes");
            assert_eq!(decoded.encode(), text, "the ticket changed on the way");
            assert_eq!(decoded.password, original.password, "the flag changed");

            let _ = A2aTicket::decode(&property_input::near(input, &text)?);

            // A good checksum over damaged bytes reaches the parsers behind it.
            let mut framed = base64check::decode(&text, "a2a ticket").expect("the text is whole");
            let place = input.int_in_range(0..=framed.len() - 1)?;
            framed[place] = input.arbitrary()?;
            let _ = A2aTicket::decode(&base64check::encode(&framed));
            let mut noise = vec![VERSION, KIND];
            let tail: Vec<u8> = habilis_network_property::collection(input, 0..=128, byte)?;
            noise.extend(tail);
            let _ = A2aTicket::decode(&base64check::encode(&noise));
            Ok(())
        });
    }
}
