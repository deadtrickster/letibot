//! Web Bot Auth: RFC 9421 signatures on every curl request, so a site behind Cloudflare can tell
//! this agent from an anonymous scraper. The shape is Cloudflare's: an Ed25519 key named by its
//! JWK thumbprint, `@authority` and `signature-agent` covered, `Signature-Agent` a bare string.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};

/// How long a request signature is good for. Cloudflare suggests about a minute; shorter is less
/// to replay and the signature is checked when the request arrives, not when the body ends.
pub const SIGNATURE_LIFETIME: Duration = Duration::from_secs(60);

/// The `tag` a request signature carries.
pub const REQUEST_TAG: &str = "web-bot-auth";

/// The `tag` the key directory's own response signature carries.
pub const DIRECTORY_TAG: &str = "http-message-signatures-directory";

/// Where the key directory lives under the `Signature-Agent` origin.
pub const DIRECTORY_PATH: &str = "/.well-known/http-message-signatures-directory";

/// The directory's media type.
pub const DIRECTORY_MEDIA_TYPE: &str = "application/http-message-signatures-directory+json";

/// One signature parameter, serialized as RFC 8941 integer or string.
#[derive(Debug, Clone)]
pub enum Param {
    Int(u64),
    Str(String),
}

/// A covered component: its serialized identifier (`"@authority"`, `"signature-agent";key="sig2"`)
/// and its value.
#[derive(Debug, Clone)]
pub struct Component {
    pub id: String,
    pub value: String,
}

impl Component {
    pub fn new(id: &str, value: &str) -> Component {
        Component {
            id: id.into(),
            value: value.into(),
        }
    }
}

/// `("@authority" "signature-agent");created=...;...`: the Signature-Input member value and the
/// `@signature-params` line are the same string.
pub fn signature_params(components: &[Component], params: &[(&str, Param)]) -> String {
    let ids: Vec<&str> = components.iter().map(|c| c.id.as_str()).collect();
    let mut out = format!("({})", ids.join(" "));
    for (name, value) in params {
        match value {
            Param::Int(n) => out.push_str(&format!(";{name}={n}")),
            Param::Str(s) => out.push_str(&format!(";{name}={}", sf_string(s))),
        }
    }
    out
}

/// The signature base of RFC 9421 section 2.5: one line per component, then the params line,
/// no trailing newline.
pub fn signature_base(components: &[Component], params_line: &str) -> String {
    let mut out = String::new();
    for c in components {
        out.push_str(&format!("{}: {}\n", c.id, c.value));
    }
    out.push_str(&format!("\"@signature-params\": {params_line}"));
    out
}

/// An RFC 8941 sf-string. Values here are ASCII by construction; `"` and `\` are escaped.
pub fn sf_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// The headers one signed request carries, ready for curl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub signature_agent: String,
    pub signature_input: String,
    pub signature: String,
}

impl SignedHeaders {
    /// `Name: value` lines, the form `curl --header @file` reads.
    pub fn lines(&self) -> String {
        format!(
            "Signature-Agent: {}\nSignature-Input: {}\nSignature: {}\n",
            self.signature_agent, self.signature_input, self.signature
        )
    }
}

/// The agent's signing key and the origin it publishes its directory at.
pub struct BotAuth {
    key: Ed25519KeyPair,
    keyid: String,
    agent: String,
    rng: SystemRandom,
}

// The key never reaches a log line or an error.
impl std::fmt::Debug for BotAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotAuth")
            .field("keyid", &self.keyid)
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

impl BotAuth {
    /// `[web_fetch] signing_key_file` and `signature_agent`. The file is a PKCS#8 PEM Ed25519
    /// key (`openssl genpkey -algorithm ed25519`) and is refused when group or others can touch it.
    pub fn load(key_file: &str, signature_agent: &str) -> Result<BotAuth, String> {
        let path = expand_home(key_file);
        check_mode(&path)?;
        let pem = std::fs::read_to_string(&path).map_err(|e| {
            format!(
                "[web_fetch] signing_key_file {} is not readable: {}",
                path.display(),
                e.kind()
            )
        })?;
        BotAuth::from_pem(&pem, signature_agent)
            .map_err(|why| format!("[web_fetch] signing_key_file {}: {why}", path.display()))
    }

    /// A key from PEM text. Errors name the shape that was wrong, never the bytes.
    pub fn from_pem(pem: &str, signature_agent: &str) -> Result<BotAuth, String> {
        let agent = agent_origin(signature_agent)?;
        let der = pem_body(pem)?;
        let key = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der)
            .map_err(|_| "not a PKCS#8 Ed25519 private key".to_string())?;
        let keyid = jwk_thumbprint(key.public_key().as_ref());
        Ok(BotAuth {
            key,
            keyid,
            agent,
            rng: SystemRandom::new(),
        })
    }

    /// The JWK SHA-256 thumbprint the signatures name as `keyid`.
    pub fn keyid(&self) -> &str {
        &self.keyid
    }

    /// The `Signature-Agent` origin, e.g. `https://bot.example.com`.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The public half as one JWK, the entry the directory publishes.
    pub fn public_jwk(&self) -> String {
        format!(
            "{{\"kty\":\"OKP\",\"crv\":\"Ed25519\",\"kid\":\"{}\",\"x\":\"{}\",\"use\":\"sig\"}}",
            self.keyid,
            URL_SAFE_NO_PAD.encode(self.key.public_key().as_ref())
        )
    }

    /// Ed25519 over `base`, standard base64.
    pub fn sign(&self, base: &str) -> String {
        STANDARD.encode(self.key.sign(base.as_bytes()).as_ref())
    }

    /// The three headers for one request to `authority`, valid from now for
    /// [`SIGNATURE_LIFETIME`], with a fresh 64-byte nonce.
    pub fn sign_request(&self, authority: &str) -> Result<SignedHeaders, String> {
        let mut nonce = [0u8; 64];
        self.rng
            .fill(&mut nonce)
            .map_err(|_| "the system random source failed".to_string())?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "the clock is before 1970".to_string())?
            .as_secs();
        Ok(self.sign_request_at(
            authority,
            now,
            now + SIGNATURE_LIFETIME.as_secs(),
            &STANDARD.encode(nonce),
        ))
    }

    /// [`BotAuth::sign_request`] with the clock and nonce given, for test vectors.
    pub fn sign_request_at(
        &self,
        authority: &str,
        created: u64,
        expires: u64,
        nonce: &str,
    ) -> SignedHeaders {
        let agent = sf_string(&self.agent);
        let components = [
            Component::new("\"@authority\"", &authority.to_ascii_lowercase()),
            Component::new("\"signature-agent\"", &agent),
        ];
        let params = signature_params(
            &components,
            &[
                ("created", Param::Int(created)),
                ("keyid", Param::Str(self.keyid.clone())),
                ("alg", Param::Str("ed25519".into())),
                ("expires", Param::Int(expires)),
                ("nonce", Param::Str(nonce.into())),
                ("tag", Param::Str(REQUEST_TAG.into())),
            ],
        );
        let sig = self.sign(&signature_base(&components, &params));
        SignedHeaders {
            signature_agent: agent,
            signature_input: format!("sig1={params}"),
            signature: format!("sig1=:{sig}:"),
        }
    }

    /// The directory response's own signature, for a directory served at `authority`: the
    /// possession proof, `"@authority";req` plus the body's `content-digest`, as Cloudflare's own
    /// demo directory signs it. Returns the Content-Digest, Signature-Input and Signature values.
    pub fn sign_directory_at(
        &self,
        authority: &str,
        created: u64,
        expires: u64,
    ) -> DirectoryHeaders {
        let digest = content_digest(self.directory().as_bytes());
        let components = [
            Component::new("\"@authority\";req", &authority.to_ascii_lowercase()),
            Component::new("\"content-digest\"", &digest),
        ];
        let params = signature_params(
            &components,
            &[
                ("created", Param::Int(created)),
                ("expires", Param::Int(expires)),
                ("keyid", Param::Str(self.keyid.clone())),
                ("alg", Param::Str("ed25519".into())),
                ("tag", Param::Str(DIRECTORY_TAG.into())),
            ],
        );
        let sig = self.sign(&signature_base(&components, &params));
        DirectoryHeaders {
            content_digest: digest,
            signature_input: format!("sig1={params}"),
            signature: format!("sig1=:{sig}:"),
        }
    }

    /// The directory body: a JWK Set holding this key, no trailing newline.
    pub fn directory(&self) -> String {
        format!("{{\"keys\":[{}]}}", self.public_jwk())
    }
}

/// The key directory response's signature headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryHeaders {
    pub content_digest: String,
    pub signature_input: String,
    pub signature: String,
}

/// RFC 9530 `Content-Digest`, sha-256.
pub fn content_digest(body: &[u8]) -> String {
    format!(
        "sha-256=:{}:",
        STANDARD.encode(ring::digest::digest(&ring::digest::SHA256, body))
    )
}

/// RFC 8037 section 2 / RFC 7638: SHA-256 over the required members in lexical order.
pub fn jwk_thumbprint(public: &[u8]) -> String {
    let canonical = format!(
        "{{\"crv\":\"Ed25519\",\"kty\":\"OKP\",\"x\":\"{}\"}}",
        URL_SAFE_NO_PAD.encode(public)
    );
    URL_SAFE_NO_PAD
        .encode(ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes()).as_ref())
}

/// `https://host[:port]`, lowercased, no path. Cloudflare reads it as the agent's origin.
pub fn agent_origin(s: &str) -> Result<String, String> {
    let t = s.trim().trim_end_matches('/');
    let rest = t.strip_prefix("https://").ok_or_else(|| {
        format!(
            "signature_agent is an https origin such as \"https://bot.example.com\", not \"{t}\""
        )
    })?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@', ' ', '"', '\\']) || !rest.is_ascii() {
        return Err(format!(
            "signature_agent is an https origin with a host and no path, not \"{t}\""
        ));
    }
    Ok(format!("https://{}", rest.to_ascii_lowercase()))
}

fn pem_body(pem: &str) -> Result<Vec<u8>, String> {
    let mut inside = false;
    let mut b64 = String::new();
    for line in pem.lines() {
        let line = line.trim();
        if line == "-----BEGIN PRIVATE KEY-----" {
            inside = true;
        } else if line == "-----END PRIVATE KEY-----" {
            return STANDARD
                .decode(b64.as_bytes())
                .map_err(|_| "the PEM body is not base64".to_string());
        } else if inside {
            b64.push_str(line);
        }
    }
    Err("no `-----BEGIN PRIVATE KEY-----` block (PKCS#8 PEM, as `openssl genpkey -algorithm ed25519` writes)".into())
}

/// A private key others can read is a key someone else may already hold.
fn check_mode(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(path).map_err(|e| {
        format!(
            "[web_fetch] signing_key_file {} is not readable: {}",
            path.display(),
            e.kind()
        )
    })?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "[web_fetch] signing_key_file {} has mode {mode:o}; a private key is 0600 or 0400 \
             (chmod 600 it)",
            path.display()
        ));
    }
    Ok(())
}

fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(p),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ED25519, UnparsedPublicKey};

    /// RFC 9421 appendix B.1.4, test-key-ed25519.
    pub(crate) const TEST_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
        MC4CAQAwBQYDK2VwBCIEIJ+DYvh6SEqVTm50DFtMDoQikTmiCqirVv9mWG9qfSnF\n\
        -----END PRIVATE KEY-----\n";
    pub(crate) const TEST_KEY_X: &str = "JrQLj5P_89iXES9-vFgrIy29clF9CC_oPPsw3c5D0bs";
    const TEST_KEYID: &str = "poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U";

    fn test_key() -> BotAuth {
        BotAuth::from_pem(TEST_KEY_PEM, "https://signature-agent.test").unwrap()
    }

    /// The draft's legacy sf-string vector (draft-ietf-webbotauth-httpsig-protocol-01, E.2.2) is
    /// the shape Cloudflare verifies today. Ed25519 is deterministic, so the bytes must match.
    #[test]
    fn the_legacy_string_vector_matches_byte_for_byte() {
        let key = test_key();
        assert_eq!(key.keyid(), TEST_KEYID);
        let nonce = "e8N7S2MFd/qrd6T2R3tdfAuuANngKI7LFtKYI/vowzk4lAZYadIX6wW25MwG7DCT9RUKAJ0qVkU0mEeLElW1qg==";
        let h = key.sign_request_at("example.com", 1735689600, 1735693200, nonce);
        assert_eq!(h.signature_agent, "\"https://signature-agent.test\"");
        assert_eq!(
            h.signature_input,
            format!(
                "sig1=(\"@authority\" \"signature-agent\");created=1735689600;keyid=\"{TEST_KEYID}\";\
                 alg=\"ed25519\";expires=1735693200;nonce=\"{nonce}\";tag=\"web-bot-auth\""
            )
        );
        assert_eq!(
            h.signature,
            "sig1=:jdq0SqOwHdyHr9+r5jw3iYZH6aNGKijYp/EstF4RQTQdi5N5YYKrD+mCT1HA1nZDsi6nJKuHxUi/5Syp3rLWBA==:"
        );
    }

    /// The dictionary-form vector (E.2.1), through the same base and params builders.
    #[test]
    fn the_dictionary_vector_matches_byte_for_byte() {
        let key = test_key();
        let components = [
            Component::new("\"@authority\"", "example.com"),
            Component::new(
                "\"signature-agent\";key=\"sig2\"",
                "\"https://signature-agent.test\"",
            ),
        ];
        let params = signature_params(
            &components,
            &[
                ("created", Param::Int(1735689600)),
                ("keyid", Param::Str(TEST_KEYID.into())),
                ("alg", Param::Str("ed25519".into())),
                ("expires", Param::Int(4889289600)),
                ("nonce", Param::Str("n9p433xm+NJ3ph3upfBIGmsuwHw387YV7Q/F+6BSpGCVjYCqQw6rznNA8PVVLySrAWsv0hQtFioQb6E1YsauiA==".into())),
                ("tag", Param::Str(REQUEST_TAG.into())),
            ],
        );
        assert_eq!(
            key.sign(&signature_base(&components, &params)),
            "CGokAoY/FrPpyuzTe1Fb2kLTAH9Idw6qSFd1+D77r1firsMRCxeuLu5e6O+ek3zQgDMAzjiXtLVfqE00xnABCQ=="
        );
    }

    /// The signed directory vector (E.2.3): `"@authority";req` and a content digest.
    #[test]
    fn the_directory_vector_matches_byte_for_byte() {
        let key = test_key();
        assert_eq!(
            key.directory(),
            format!(
                "{{\"keys\":[{{\"kty\":\"OKP\",\"crv\":\"Ed25519\",\"kid\":\"{TEST_KEYID}\",\
                 \"x\":\"{TEST_KEY_X}\",\"use\":\"sig\"}}]}}"
            )
        );
        let digest = content_digest(key.directory().as_bytes());
        assert_eq!(
            digest,
            "sha-256=:CADMT2aBdV/rqQr/NIru64ERQkCobVvllA4V0fLFDu0=:"
        );
        let components = [
            Component::new("\"@authority\";req", "signature-agent.test"),
            Component::new("\"content-digest\"", &digest),
        ];
        let params = signature_params(
            &components,
            &[
                ("created", Param::Int(1735689600)),
                ("expires", Param::Int(4889289600)),
                ("keyid", Param::Str(TEST_KEYID.into())),
                ("tag", Param::Str(DIRECTORY_TAG.into())),
            ],
        );
        assert_eq!(
            key.sign(&signature_base(&components, &params)),
            "l6P8R67tm3kujAxbHWio7ll01qrEZ0dKD/WWlGhNYEmTnFZM8Wt0VQ9zqGfvo7T/UMkBxsigzChM1Gpz7gOVBg=="
        );
    }

    /// Cloudflare's directory shape, checked against the published public key alone.
    #[test]
    fn the_directory_signature_verifies_against_the_published_key() {
        let key = test_key();
        let h = key.sign_directory_at("Signature-Agent.test", 1735689600, 1767225600);
        assert_eq!(
            h.content_digest,
            "sha-256=:CADMT2aBdV/rqQr/NIru64ERQkCobVvllA4V0fLFDu0=:"
        );
        let params = h.signature_input.strip_prefix("sig1=").unwrap();
        assert!(params.starts_with("(\"@authority\";req \"content-digest\");created=1735689600;"));
        assert!(params.ends_with(";alg=\"ed25519\";tag=\"http-message-signatures-directory\""));
        let base = format!(
            "\"@authority\";req: signature-agent.test\n\"content-digest\": {}\n\"@signature-params\": {params}",
            h.content_digest
        );
        let raw = STANDARD
            .decode(
                h.signature
                    .strip_prefix("sig1=:")
                    .unwrap()
                    .strip_suffix(':')
                    .unwrap(),
            )
            .unwrap();
        let x = URL_SAFE_NO_PAD.decode(TEST_KEY_X).unwrap();
        UnparsedPublicKey::new(&ED25519, x)
            .verify(base.as_bytes(), &raw)
            .unwrap();
    }

    #[test]
    fn a_fresh_request_signature_has_a_new_nonce_and_a_short_life() {
        let key = test_key();
        let a = key.sign_request("Example.COM").unwrap();
        let b = key.sign_request("example.com").unwrap();
        assert_ne!(a.signature_input, b.signature_input);
        let field = |s: &str, name: &str| -> u64 {
            s.split(';')
                .find_map(|p| p.strip_prefix(&format!("{name}=")))
                .unwrap()
                .parse()
                .unwrap()
        };
        let created = field(&a.signature_input, "created");
        let expires = field(&a.signature_input, "expires");
        assert_eq!(expires - created, SIGNATURE_LIFETIME.as_secs());
    }

    #[test]
    fn the_agent_is_an_https_origin_and_nothing_else() {
        assert_eq!(
            agent_origin("https://Bot.Example.com/").unwrap(),
            "https://bot.example.com"
        );
        assert_eq!(
            agent_origin("https://bot.example.com:8443").unwrap(),
            "https://bot.example.com:8443"
        );
        for bad in [
            "http://bot.example.com",
            "https://",
            "https://bot.example.com/jwks",
            "bot.example.com",
            "https://a\"b",
        ] {
            assert!(agent_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn errors_never_carry_key_material() {
        let garbage =
            "-----BEGIN PRIVATE KEY-----\nAAAAsecretsecretAAAA\n-----END PRIVATE KEY-----\n";
        let e = BotAuth::from_pem(garbage, "https://a.test").unwrap_err();
        assert!(!e.contains("secret"), "{e}");
        let dbg = format!("{:?}", test_key());
        assert!(!dbg.contains("MC4C") && dbg.contains(TEST_KEYID), "{dbg}");
    }

    #[test]
    fn a_key_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("letibot-botauth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key.pem");
        std::fs::write(&path, TEST_KEY_PEM).unwrap();
        let p = path.to_str().unwrap();
        for (mode, ok) in [
            (0o644, false),
            (0o640, false),
            (0o604, false),
            (0o600, true),
            (0o400, true),
        ] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let r = BotAuth::load(p, "https://signature-agent.test");
            assert_eq!(r.is_ok(), ok, "mode {mode:o}: {r:?}");
            if let Err(e) = r {
                assert!(!e.contains("MC4C"), "{e}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
