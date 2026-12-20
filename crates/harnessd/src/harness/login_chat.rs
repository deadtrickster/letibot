//! `/login chat` and `/logout chat`: link a LibreChat account to `letibot-mcp head-api` by the
//! device code LibreChat shows, and revoke a linked label.
//!
//! The head API owns the pairing state and the token file; this daemon is the operator's hand. It
//! finds the server through `head-api.json` in the data directory (the address and the operator
//! secret the server wrote there at start) and asks its operator routes to look up, approve, deny,
//! list or revoke. The token itself never passes through here: the server mints it, writes the
//! `<label> <token> <date>` line and hands it to LibreChat on the pair's one poll.

use serde_json::Value;

use crate::nag_pause::NagBy;
use crate::slash::{LoginChatVerb, SlashReply};

use super::Harness;

/// Where the head API's own server is, as `head-api.json` records it.
#[derive(Debug, Clone)]
struct HeadApi {
    endpoint: letibot_http::Endpoint,
    secret: String,
    path: std::path::PathBuf,
}

fn no_server(why: &str) -> String {
    format!(
        "{why}. Start it with `letibot-mcp head-api --listen ADDR:PORT --token-file PATH` \
         (docs/remote-control.md) and try again."
    )
}

/// Where `head-api.json` is. A test points it at its own file rather than the data directory's -
/// a static, not the environment: sibling tests write the environment concurrently, and a read
/// that races a `setenv` in another thread can miss the variable.
#[cfg(test)]
static STATE_OVERRIDE: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_state_override(path: Option<std::path::PathBuf>) {
    *STATE_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

fn state_path() -> Result<std::path::PathBuf, String> {
    #[cfg(test)]
    if let Some(path) = STATE_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Ok(path);
    }
    letibot_paths::head_api_state()
        .ok_or_else(|| no_server("no data directory, so no head-api.json to read"))
}

fn head_api() -> Result<HeadApi, String> {
    let path = state_path()?;
    let text = std::fs::read_to_string(&path).map_err(|e| {
        no_server(&format!(
            "no head-api is running on this box: cannot read {} ({e})",
            path.display()
        ))
    })?;
    let v: Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "{}: not JSON ({e}); was it written by letibot-mcp head-api?",
            path.display()
        )
    })?;
    let listen = v.get("listen").and_then(Value::as_str).unwrap_or("").trim();
    let secret = v
        .get("operator_secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if listen.is_empty() || secret.is_empty() {
        return Err(format!(
            "{}: no listen address or operator secret; was it written by letibot-mcp head-api?",
            path.display()
        ));
    }
    let mut endpoint =
        letibot_http::Endpoint::parse(listen).map_err(|e| format!("{}: {e}", path.display()))?;
    // The daemon says a refusal to the operator's face; a dead server must not hold a turn's
    // slash for three minutes.
    endpoint.connect_timeout = std::time::Duration::from_secs(3);
    endpoint.read_timeout = std::time::Duration::from_secs(10);
    Ok(HeadApi {
        endpoint,
        secret: secret.to_string(),
        path,
    })
}

/// The error sentence from a head-api answer: its JSON `error.message`, else the body's short
/// text, never a token.
fn refusal_of(status: u16, body: &str) -> String {
    let said = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.trim().chars().take(200).collect());
    if said.is_empty() {
        format!("HTTP {status}")
    } else {
        said
    }
}

fn operator_call(
    api: &HeadApi,
    method: &str,
    route: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let auth = format!("Bearer {}", api.secret);
    let json = body.map(|b| b.to_string()).unwrap_or_default();
    let headers: Vec<(&str, &str)> = vec![
        ("Authorization", auth.as_str()),
        ("Accept", "application/json"),
    ];
    let req = if method == "GET" {
        letibot_http::Request::get(route).with_headers(&headers)
    } else {
        letibot_http::Request::post_json(route, &json).with_headers(&headers)
    };
    match letibot_http::send(&api.endpoint, req) {
        Ok(body) => {
            let text = body
                .read_to_string()
                .map_err(|e| format!("{}: the answer was cut short: {e}", api.path.display()))?;
            serde_json::from_str(&text)
                .map_err(|e| format!("{}: the answer was not JSON: {e}", api.path.display()))
        }
        Err(letibot_http::HttpError::Status { code, body, .. }) => Err(refusal_of(code, &body)),
        Err(e) => Err(no_server(&format!(
            "the head API at {} did not answer: {e}",
            api.endpoint.authority()
        ))),
    }
}

impl Harness {
    fn operator_only(&self, verb: &str, by: NagBy) -> Option<SlashReply> {
        if by == NagBy::Operator {
            return None;
        }
        Some(SlashReply {
            lines: vec![format!(
                "`/{verb}` is the operator's verb: {} cannot link a LibreChat account to the head \
                 API. Ask the operator, or run `/login chat` from a head to see the linked \
                 accounts.",
                by.words()
            )],
            ok: false,
        })
    }

    /// `/login chat [CODE|deny CODE]`. Approving mints a token in the head API and appends the
    /// `<label> <token> <date>` line; the operator confirms it at the head first, which is what
    /// puts this verb behind a person's own keystroke.
    pub(crate) fn login_chat_verb(&mut self, want: LoginChatVerb, by: NagBy) -> SlashReply {
        if let Some(refusal) = self.operator_only("login chat", by) {
            return refusal;
        }
        let api = match head_api() {
            Ok(a) => a,
            Err(why) => {
                return SlashReply {
                    lines: vec![why],
                    ok: false,
                };
            }
        };
        match want {
            LoginChatVerb::List => match operator_call(&api, "GET", "/v1/operator/links", None) {
                Ok(v) => SlashReply {
                    lines: link_lines(&v),
                    ok: true,
                },
                Err(why) => SlashReply {
                    lines: vec![why],
                    ok: false,
                },
            },
            LoginChatVerb::Approve { code } => {
                let body = serde_json::json!({ "code": code });
                let looked =
                    match operator_call(&api, "POST", "/v1/operator/pair/lookup", Some(&body)) {
                        Ok(v) => v,
                        Err(why) => {
                            return SlashReply {
                                lines: vec![format!("pairing code `{code}` was not linked: {why}")],
                                ok: false,
                            };
                        }
                    };
                let state = looked
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("pending");
                if state != "pending" {
                    return SlashReply {
                        lines: vec![format!(
                            "pairing code `{code}` is {state} — ask LibreChat for a new code"
                        )],
                        ok: false,
                    };
                }
                let account = looked
                    .get("account_hint")
                    .and_then(Value::as_str)
                    .unwrap_or(&code)
                    .to_string();
                match operator_call(&api, "POST", "/v1/operator/pair/approve", Some(&body)) {
                    Ok(v) => {
                        let label = v
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or("librechat:?")
                            .to_string();
                        let created = v.get("created").and_then(Value::as_str).unwrap_or("");
                        SlashReply {
                            lines: vec![format!(
                                "linked LibreChat account {account} as `{label}`{since} — its token \
                                 is in the head-api file (0600) and LibreChat picks it up on its next \
                                 poll. It can drive sessions you expose with `/remote-control`. \
                                 `/logout chat {label}` revokes it.",
                                since = if created.is_empty() {
                                    String::new()
                                } else {
                                    format!(" (since {created})")
                                }
                            )],
                            ok: true,
                        }
                    }
                    Err(why) => SlashReply {
                        lines: vec![format!("pairing code `{code}` was not linked: {why}")],
                        ok: false,
                    },
                }
            }
            LoginChatVerb::Deny { code } => {
                let body = serde_json::json!({ "code": code });
                match operator_call(&api, "POST", "/v1/operator/pair/deny", Some(&body)) {
                    Ok(_) => SlashReply {
                        lines: vec![format!(
                            "declined pairing code `{code}` — LibreChat hears denied on its next \
                             poll, and nothing was linked"
                        )],
                        ok: true,
                    },
                    Err(why) => SlashReply {
                        lines: vec![format!("pairing code `{code}` was not declined: {why}")],
                        ok: false,
                    },
                }
            }
        }
    }

    /// `/logout chat LABEL`: take the label's lines out of the head-api token file. The server
    /// reloads the file on the next request, so the revoked token is refused at once.
    pub(crate) fn logout_chat_verb(&mut self, label: &str, by: NagBy) -> SlashReply {
        if let Some(refusal) = self.operator_only("logout chat", by) {
            return refusal;
        }
        let api = match head_api() {
            Ok(a) => a,
            Err(why) => {
                return SlashReply {
                    lines: vec![why],
                    ok: false,
                };
            }
        };
        let body = serde_json::json!({ "label": label });
        match operator_call(&api, "POST", "/v1/operator/revoke", Some(&body)) {
            Ok(v) => {
                let revoked = v.get("revoked").and_then(Value::as_u64).unwrap_or(0);
                if revoked == 0 {
                    return SlashReply {
                        lines: vec![format!(
                            "no token is labelled `{label}` — `/login chat` lists the linked labels"
                        )],
                        ok: false,
                    };
                }
                let names: Vec<String> = v
                    .get("labels")
                    .and_then(Value::as_array)
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|r| r.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let denied = v.get("denied").and_then(Value::as_u64).unwrap_or(0);
                let named = if names.is_empty() {
                    label.to_string()
                } else {
                    names.join(", ")
                };
                SlashReply {
                    lines: vec![format!(
                        "revoked {named} — the head API stops accepting that token at once{waited}",
                        waited = if denied > 0 {
                            format!(", and {denied} waiting pairing(s) were declined")
                        } else {
                            String::new()
                        }
                    )],
                    ok: true,
                }
            }
            Err(why) => SlashReply {
                lines: vec![format!("`{label}` was not revoked: {why}")],
                ok: false,
            },
        }
    }
}

/// The listing `/login chat` answers with: each label and the date it was linked.
fn link_lines(v: &Value) -> Vec<String> {
    let links = v
        .get("links")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if links.is_empty() {
        return vec![
            "no LibreChat account is linked to the head API yet — `/login chat CODE` links one, \
             with the code LibreChat shows"
                .into(),
        ];
    }
    let mut lines = vec![format!("linked to the head API ({}):", links.len())];
    for link in links {
        let label = link.get("label").and_then(Value::as_str).unwrap_or("?");
        let created = link.get("created").and_then(Value::as_str).unwrap_or("");
        lines.push(if created.is_empty() {
            format!("  {label}  (date unknown)")
        } else {
            format!("  {label}  (since {created})")
        });
    }
    lines.push("`/logout chat LABEL` revokes one".into());
    lines
}
