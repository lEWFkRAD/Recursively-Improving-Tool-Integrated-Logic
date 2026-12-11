use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use p256::ecdsa::signature::Verifier;
use p256::ecdsa::Signature;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use url::{Host, Url};

use crate::crypto::{
    decode_b64url, decode_compressed_pubkey_bytes, decode_verifying_key, derive_peer_id,
    encode_b64url, PeerIdentity,
};
use crate::error::{PeerError, Result};

/// Current protocol version for Agent Contact Cards.
pub const CARD_VERSION: u8 = 1;
/// Maximum display name length in Unicode scalar values (chars).
pub const MAX_CARD_NAME_CHARS: usize = 48;
/// URI scheme for Modesty peer contact cards.
pub const PEER_URI_SCHEME: &str = "modesty";
/// URI host for Modesty peer contact cards.
pub const PEER_URI_HOST: &str = "peer";

/// Signed Agent Contact Card shared via QR code or copy-paste URI (`modesty://peer?...`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCard {
    pub v: u8,
    pub id: String,
    pub name: String,
    pub relay: String,
    pub ik: String,
    pub ek: String,
    pub inv: String,
    pub sig: String,
}

impl ContactCard {
    /// Creates and signs a new v1 `ContactCard` for `identity`.
    pub fn create(
        identity: &PeerIdentity,
        name: &str,
        relay: &str,
        inv: &str,
        allow_http_local: bool,
    ) -> Result<Self> {
        validate_card_name(name)?;
        let normalized_relay = validate_relay_url(relay, allow_http_local)?;
        validate_invite_format(inv)?;

        let id = identity.peer_id().to_string();
        let ik = identity.id_pk_b64();
        let ek = identity.enc_pk_b64();
        let canonical = canonical_card_string(&id, name, &normalized_relay, &ik, &ek, inv);
        let sig = encode_b64url(&identity.sign_bytes(canonical.as_bytes()));

        Ok(Self {
            v: CARD_VERSION,
            id,
            name: name.to_string(),
            relay: normalized_relay,
            ik,
            ek,
            inv: inv.to_string(),
            sig,
        })
    }

    /// Serializes this contact card into a `modesty://peer?v=1&id=...` URI.
    pub fn to_uri(&self) -> String {
        let mut url =
            Url::parse(&format!("{PEER_URI_SCHEME}://{PEER_URI_HOST}")).expect("static valid url");
        url.query_pairs_mut()
            .append_pair("v", &self.v.to_string())
            .append_pair("id", &self.id)
            .append_pair("name", &self.name)
            .append_pair("relay", &self.relay)
            .append_pair("ik", &self.ik)
            .append_pair("ek", &self.ek)
            .append_pair("inv", &self.inv)
            .append_pair("sig", &self.sig);
        url.into()
    }

    /// Parses and cryptographically verifies a `modesty://peer?...` URI.
    ///
    /// Verifies `v == 1`, valid name/relay/keys/invite, `derive_peer_id(ik) == id`,
    /// and the P-256 ECDSA signature over the canonical card string.
    pub fn from_uri(uri: &str, allow_http_local: bool) -> Result<Self> {
        let parsed = Url::parse(uri.trim())
            .map_err(|e| PeerError::InvalidCard(format!("invalid URI syntax: {e}")))?;

        if parsed.scheme() != PEER_URI_SCHEME {
            return Err(PeerError::InvalidCard(format!(
                "unexpected URI scheme '{}', expected '{PEER_URI_SCHEME}'",
                parsed.scheme()
            )));
        }
        if parsed.host_str() != Some(PEER_URI_HOST) {
            return Err(PeerError::InvalidCard(format!(
                "unexpected URI host '{:?}', expected '{PEER_URI_HOST}'",
                parsed.host_str()
            )));
        }
        if !parsed.path().is_empty() && parsed.path() != "/" {
            return Err(PeerError::InvalidCard(format!(
                "unexpected URI path '{}'",
                parsed.path()
            )));
        }

        let mut v_str: Option<String> = None;
        let mut id: Option<String> = None;
        let mut name: Option<String> = None;
        let mut relay: Option<String> = None;
        let mut ik: Option<String> = None;
        let mut ek: Option<String> = None;
        let mut inv: Option<String> = None;
        let mut sig: Option<String> = None;

        for (k, val) in parsed.query_pairs() {
            let slot = match k.as_ref() {
                "v" => &mut v_str,
                "id" => &mut id,
                "name" => &mut name,
                "relay" => &mut relay,
                "ik" => &mut ik,
                "ek" => &mut ek,
                "inv" => &mut inv,
                "sig" => &mut sig,
                _ => continue,
            };
            if slot.is_some() {
                return Err(PeerError::InvalidCard(format!(
                    "duplicate query parameter '{k}'"
                )));
            }
            *slot = Some(val.into_owned());
        }

        let v: u8 = v_str
            .ok_or_else(|| PeerError::InvalidCard("missing 'v' parameter".to_string()))?
            .parse()
            .map_err(|_| PeerError::InvalidCard("invalid 'v' parameter".to_string()))?;

        let card = Self {
            v,
            id: id.ok_or_else(|| PeerError::InvalidCard("missing 'id' parameter".to_string()))?,
            name: name
                .ok_or_else(|| PeerError::InvalidCard("missing 'name' parameter".to_string()))?,
            relay: relay
                .ok_or_else(|| PeerError::InvalidCard("missing 'relay' parameter".to_string()))?,
            ik: ik.ok_or_else(|| PeerError::InvalidCard("missing 'ik' parameter".to_string()))?,
            ek: ek.ok_or_else(|| PeerError::InvalidCard("missing 'ek' parameter".to_string()))?,
            inv: inv
                .ok_or_else(|| PeerError::InvalidCard("missing 'inv' parameter".to_string()))?,
            sig: sig
                .ok_or_else(|| PeerError::InvalidCard("missing 'sig' parameter".to_string()))?,
        };

        card.verify(allow_http_local)?;
        Ok(card)
    }

    /// Validates all fields, checks `derive_peer_id(ik) == id`, and verifies the ECDSA signature.
    pub fn verify(&self, allow_http_local: bool) -> Result<()> {
        if self.v != CARD_VERSION {
            return Err(PeerError::InvalidCard(format!(
                "unsupported contact card version {}",
                self.v
            )));
        }
        validate_card_name(&self.name)?;
        let normalized_relay = validate_relay_url(&self.relay, allow_http_local)?;
        if self.relay != normalized_relay {
            return Err(PeerError::InvalidCard(
                "card relay URL is not in canonical normalized form".to_string(),
            ));
        }
        validate_invite_format(&self.inv)?;

        let ik_bytes = decode_compressed_pubkey_bytes(&self.ik)?;
        let _ek_bytes = decode_compressed_pubkey_bytes(&self.ek)?;

        let derived_id = derive_peer_id(&ik_bytes);
        if derived_id.as_bytes().ct_eq(self.id.as_bytes()).unwrap_u8() != 1 {
            return Err(PeerError::InvalidCard(format!(
                "card id '{}' does not match derived peer id '{}'",
                self.id, derived_id
            )));
        }

        let vk = decode_verifying_key(&self.ik)?;
        let sig_bytes = decode_b64url(&self.sig)?;
        let signature =
            Signature::from_slice(&sig_bytes).map_err(|_| PeerError::InvalidSignature)?;
        let canonical = canonical_card_string(
            &self.id,
            &self.name,
            &self.relay,
            &self.ik,
            &self.ek,
            &self.inv,
        );
        vk.verify(canonical.as_bytes(), &signature)
            .map_err(|_| PeerError::InvalidSignature)
    }
}

/// Builds the canonical signing string per spec section 3.1:
/// `modesty-card-v1\n{id}\n{name}\n{relay}\n{ik}\n{ek}\n{inv}`.
pub fn canonical_card_string(
    id: &str,
    name: &str,
    relay: &str,
    ik: &str,
    ek: &str,
    inv: &str,
) -> String {
    format!("modesty-card-v1\n{id}\n{name}\n{relay}\n{ik}\n{ek}\n{inv}")
}

fn validate_card_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(PeerError::InvalidCard(
            "display name must be non-empty".to_string(),
        ));
    }
    if name.chars().count() > MAX_CARD_NAME_CHARS {
        return Err(PeerError::InvalidCard(format!(
            "display name exceeds {MAX_CARD_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(PeerError::InvalidCard(
            "display name cannot contain control characters".to_string(),
        ));
    }
    Ok(())
}

fn validate_invite_format(inv: &str) -> Result<()> {
    let bytes = decode_b64url(inv)
        .map_err(|_| PeerError::InvalidCard("invite token is not valid base64url".to_string()))?;
    if bytes.len() != 16 {
        return Err(PeerError::InvalidCard(format!(
            "invite token must be 16 bytes, got {} bytes",
            bytes.len()
        )));
    }
    Ok(())
}

/// Validates a relay base URL.
///
/// By default, requires `https://`, no embedded credentials, no query/fragment, and rejects
/// loopback/private/link-local/metadata IP literals and `localhost` / `.local` hostnames.
/// When `allow_http_local` is `true` (local development and tests), `http://` and loopback
/// addresses (`127.0.0.1`, `::1`, `localhost`) are permitted.
pub fn validate_relay_url(raw: &str, allow_http_local: bool) -> Result<String> {
    if raw.chars().any(|c| c.is_control()) {
        return Err(PeerError::InvalidRelayUrl(
            "relay URL must not contain control characters".to_string(),
        ));
    }
    if raw != raw.trim() {
        return Err(PeerError::InvalidRelayUrl(
            "relay URL must not contain leading or trailing whitespace".to_string(),
        ));
    }

    let parsed =
        Url::parse(raw).map_err(|e| PeerError::InvalidRelayUrl(format!("invalid URL: {e}")))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(PeerError::InvalidRelayUrl(
            "relay URL must not contain credentials".to_string(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(PeerError::InvalidRelayUrl(
            "relay URL must not contain query or fragment".to_string(),
        ));
    }

    let scheme = parsed.scheme();
    let host = parsed
        .host()
        .ok_or_else(|| PeerError::InvalidRelayUrl("relay URL missing host".to_string()))?;

    let is_local_host = match &host {
        Host::Domain(d) => {
            let lower = d.to_ascii_lowercase();
            let host_no_dot = lower.trim_end_matches('.');
            host_no_dot == "localhost" || host_no_dot.ends_with(".localhost")
        }
        Host::Ipv4(v4) => v4.is_loopback(),
        Host::Ipv6(v6) => v6.is_loopback(),
    };

    match scheme {
        "https" => {}
        "http" if allow_http_local && is_local_host => {}
        "http" => {
            return Err(PeerError::InvalidRelayUrl(
                "relay URL must use https:// (http:// only allowed for local loopback when allow_http_local=true)"
                    .to_string(),
            ));
        }
        other => {
            return Err(PeerError::InvalidRelayUrl(format!(
                "unsupported relay URL scheme '{other}'"
            )));
        }
    }

    match host {
        Host::Domain(domain) => {
            let lower = domain.to_ascii_lowercase();
            let host_no_dot = lower.trim_end_matches('.');
            if host_no_dot.is_empty() {
                return Err(PeerError::InvalidRelayUrl(
                    "relay URL has empty host".to_string(),
                ));
            }
            if !allow_http_local
                && (host_no_dot == "localhost"
                    || host_no_dot.ends_with(".localhost")
                    || host_no_dot == "local"
                    || host_no_dot.ends_with(".local")
                    || host_no_dot == "internal"
                    || host_no_dot.ends_with(".internal")
                    || host_no_dot == "home.arpa"
                    || host_no_dot.ends_with(".home.arpa")
                    || host_no_dot == "localdomain"
                    || host_no_dot.ends_with(".localdomain"))
            {
                return Err(PeerError::InvalidRelayUrl(format!(
                    "blocked local/internal relay host '{domain}'"
                )));
            }
        }
        Host::Ipv4(v4) => {
            if is_blocked_ip(IpAddr::V4(v4)) && !(allow_http_local && v4.is_loopback()) {
                return Err(PeerError::InvalidRelayUrl(format!(
                    "blocked relay IP address '{v4}'"
                )));
            }
        }
        Host::Ipv6(v6) => {
            if is_blocked_ip(IpAddr::V6(v6)) && !(allow_http_local && v6.is_loopback()) {
                return Err(PeerError::InvalidRelayUrl(format!(
                    "blocked relay IP address '{v6}'"
                )));
            }
        }
    }

    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Returns `true` for loopback, private, link-local, unspecified, multicast, CGNAT, and
/// documentation/reserved IP ranges (SSRF guard).
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 0 // 0.0.0.0/8
        || o[0] == 10 // RFC 1918
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // RFC 6598 CGNAT
        || o[0] == 127 // loopback
        || (o[0] == 169 && o[1] == 254) // link-local / cloud metadata
        || (o[0] == 172 && (o[1] & 0b1111_0000) == 16) // RFC 1918
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // TEST-NET-1
        || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 6to4 relay anycast
        || (o[0] == 192 && o[1] == 168) // RFC 1918
        || (o[0] == 198 && (o[1] & 0b1111_1110) == 18) // RFC 2544 benchmarking
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // TEST-NET-2
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // TEST-NET-3
        || o[0] >= 224 // multicast & reserved/broadcast
}

fn is_blocked_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    if v6.is_unspecified() || v6.is_loopback() {
        return true;
    }
    let segs = v6.segments();
    if segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0 {
        let v4 = Ipv4Addr::from(((segs[6] as u32) << 16) | (segs[7] as u32));
        return is_blocked_ipv4(v4);
    }
    (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001) // NAT64 local-use
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0) // Discard-only
        || (segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0xffff && segs[5] == 0)
        || (segs[0] == 0x2001 && (segs[1] & 0xfe00) == 0x0000) // Teredo / IETF protocol
        || (segs[0] == 0x2001 && segs[1] == 0x0db8) // Documentation
        || (segs[0] == 0x3fff && (segs[1] & 0xf000) == 0x0000) // Documentation RFC 9637
        || segs[0] == 0x5f00 // SRv6 SIDs
        || segs[0] == 0x2002 // 6to4
        || (segs[0] & 0xfe00) == 0xfc00 // ULA
        || (segs[0] & 0xffc0) == 0xfe80 // link-local
        || (segs[0] & 0xffc0) == 0xfec0 // deprecated site-local
        || (segs[0] & 0xff00) == 0xff00 // multicast
}
