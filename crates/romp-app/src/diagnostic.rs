//! The diagnostic block "Copy log" puts in front of the journal, and the filter that keeps
//! secrets and personal details out of whatever gets copied: tokens, passwords, cookies,
//! e-mail addresses, the user's home folder (shown as `~`) and RAM dumps.

use tr::tr;

/// What the diagnostic block reports, gathered by the caller; `block` only formats it.
pub struct Snapshot {
    /// The version as shown to the player, `Hucflix 9` on a Hucflix build.
    pub version: String,
    /// System and architecture, like `linux x86_64`.
    pub system: String,
    /// One line per installed core, already formatted: name, origin and version.
    pub cores: Vec<String>,
    /// Whether this computer can create a Vulkan device.
    pub vulkan_available: bool,
    /// The consoles with a graphics choice, with whether they use Vulkan.
    pub graphics_choices: Vec<(String, bool)>,
    /// A Vulkan-to-OpenGL fallback in progress or waiting.
    pub fallback: Fallback,
    /// The fast-forward speed, `u8::MAX` for unlimited.
    pub fast_forward: u8,
    /// Whether the RomM server answers.
    pub romm: Romm,
    /// When the last save sync succeeded, already formatted, if ever.
    pub last_save_sync: Option<String>,
    /// When the last save sync failed and why, already formatted, if ever.
    pub last_save_error: Option<String>,
    /// The Nuzlocke tracking state.
    pub nuzlocke: Nuzlocke,
}

pub enum Fallback {
    None,
    /// A game will be started again on OpenGL once it has closed.
    RetryWaiting,
    /// A game is being tried on OpenGL right now, named by its core.
    Trying(String),
}

pub enum Romm {
    NotSignedIn,
    Unreachable,
    Reachable,
}

pub enum Nuzlocke {
    NotTracking,
    /// A game is tracked but the Atelier has not been sent anything yet.
    NoSendYet,
    /// The last send to the Atelier, when it was and whether it succeeded.
    Sent {
        at: String,
        ok: bool,
    },
}

/// The block put in front of the journal when it is copied.
pub fn block(s: &Snapshot) -> String {
    let mut out = String::from("── ");
    out.push_str(&tr!("Rompagnons diagnostic"));
    out.push_str(" ──\n");
    out.push_str(&tr!("Version: {0}", s.version));
    out.push('\n');
    out.push_str(&tr!("System: {0}", s.system));
    out.push('\n');
    out.push_str(&tr!("Installed cores:"));
    out.push('\n');
    if s.cores.is_empty() {
        out.push_str(&tr!("  none"));
        out.push('\n');
    } else {
        for core in &s.cores {
            out.push_str("  ");
            out.push_str(core);
            out.push('\n');
        }
    }
    let graphics = if s.vulkan_available {
        tr!("Vulkan available")
    } else {
        tr!("Vulkan unavailable, OpenGL everywhere")
    };
    out.push_str(&tr!("Graphics: {0}", graphics));
    out.push('\n');
    if !s.graphics_choices.is_empty() {
        let choices = s
            .graphics_choices
            .iter()
            .map(|(name, vulkan)| {
                let mode = if *vulkan {
                    tr!("Vulkan")
                } else {
                    tr!("OpenGL")
                };
                format!("{name} = {mode}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&tr!("Graphics choice: {0}", choices));
        out.push('\n');
    }
    let fallback = match &s.fallback {
        Fallback::None => tr!("OpenGL fallback: none"),
        Fallback::RetryWaiting => tr!("OpenGL fallback: a game will be retried on OpenGL"),
        Fallback::Trying(core) => tr!("OpenGL fallback: trying {0} now", core),
    };
    out.push_str(&fallback);
    out.push('\n');
    let fast_forward = if s.fast_forward == u8::MAX {
        tr!("Fast forward: unlimited")
    } else {
        tr!("Fast forward: x{0}", s.fast_forward)
    };
    out.push_str(&fast_forward);
    out.push('\n');
    let romm = match s.romm {
        Romm::NotSignedIn => tr!("RomM: not signed in"),
        Romm::Unreachable => tr!("RomM: server unreachable"),
        Romm::Reachable => tr!("RomM: reachable"),
    };
    out.push_str(&romm);
    out.push('\n');
    let sync = match &s.last_save_sync {
        Some(at) => tr!("Last save sync: {0}", at),
        None => tr!("Last save sync: never"),
    };
    out.push_str(&sync);
    out.push('\n');
    let error = match &s.last_save_error {
        Some(e) => tr!("Last save sync error: {0}", e),
        None => tr!("Last save sync error: none"),
    };
    out.push_str(&error);
    out.push('\n');
    let nuzlocke = match &s.nuzlocke {
        Nuzlocke::NotTracking => tr!("Nuzlocke tracking: none running"),
        Nuzlocke::NoSendYet => tr!("Nuzlocke tracking: running, nothing sent yet"),
        Nuzlocke::Sent { at, ok: true } => tr!("Nuzlocke tracking: last send {0}, succeeded", at),
        Nuzlocke::Sent { at, ok: false } => tr!("Nuzlocke tracking: last send {0}, failed", at),
    };
    out.push_str(&nuzlocke);
    out.push('\n');
    out.push_str("── ");
    out.push_str(&tr!("End of diagnostic"));
    out.push_str(" ──");
    out
}

/// The text to copy, with everything that must not leave the computer taken out: the home
/// folder becomes `~`, and tokens, passwords, cookies, e-mail addresses and RAM dumps are redacted.
pub fn sanitize(text: &str, home: Option<&str>) -> String {
    let replaced = match home.filter(|h| !h.is_empty()) {
        Some(home) => text.replace(home, "~"),
        None => text.to_string(),
    };
    let without_dumps = redact_ram_dumps(&replaced);
    let without_secrets = redact_secrets(&without_dumps);
    redact_emails(&without_secrets)
}

/// `sanitize` with this computer's home folder.
pub fn sanitize_all(text: &str) -> String {
    let home = dirs::home_dir().and_then(|h| h.to_str().map(str::to_string));
    sanitize(text, home.as_deref())
}

/// A line that is mostly hex bytes, like a memory dump, leaves entirely.
fn redact_ram_dumps(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            let body = line.strip_suffix('\n').unwrap_or(line);
            if looks_like_ram_dump(body) {
                let mut out = "[RAM data]".to_string();
                if line.ends_with('\n') {
                    out.push('\n');
                }
                out
            } else {
                line.to_string()
            }
        })
        .collect()
}

/// Whether a line looks like a memory dump: at least four hex words, as an address like
/// `0x00007f12` or plain bytes like `48 65 6c 6c`.
fn looks_like_ram_dump(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || c == ':')
        .filter(|word| {
            let hex = word.strip_prefix("0x").unwrap_or(word);
            (2..=16).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .count()
        >= 4
}

/// Keys whose value must never be copied: credentials, tokens and cookies.
const SECRET_KEYS: [&str; 13] = [
    "authorization",
    "proxy-authorization",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "password",
    "passwd",
    "secret",
    "api_key",
    "apikey",
    "cookie",
    "set-cookie",
];

/// The value separators that end a secret: what an HTTP header or a form field stops at.
fn ends_secret(byte: u8) -> bool {
    matches!(
        byte,
        b' ' | b'\t' | b'\n' | b'\r' | b',' | b';' | b'&' | b')' | b'"' | b'<'
    )
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

/// A JWT always starts with `eyJ` (base64 of `{"`).
fn is_jwt(word: &str) -> bool {
    word.len() >= 20
        && word.starts_with("eyJ")
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// `key=value` and `key: value` pairs for the keys above, `Bearer`/`Basic` credentials and
/// JWTs have their value replaced with `[redacted]`. An `Authorization` header is redacted
/// to the end of its line, since its value is a scheme plus a token.
fn redact_secrets(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut segment = 0;
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_word_byte(bytes[i]) {
            i += 1;
        }
        let word = &text[start..i];
        let lower = word.to_ascii_lowercase();
        let key = SECRET_KEYS.contains(&lower.as_str());
        let scheme = lower == "bearer" || lower == "basic";
        if key || scheme {
            let mut j = i;
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            let sep = j < bytes.len() && (bytes[j] == b'=' || bytes[j] == b':');
            if sep || scheme {
                let mut k = if sep { j + 1 } else { j };
                while k < bytes.len() && bytes[k] == b' ' {
                    k += 1;
                }
                let value_end = if lower == "authorization" || lower == "proxy-authorization" {
                    // The whole header value goes, scheme and token alike.
                    (k..bytes.len())
                        .find(|&p| bytes[p] == b'\n')
                        .unwrap_or(bytes.len())
                } else {
                    (k..bytes.len())
                        .find(|&p| ends_secret(bytes[p]))
                        .unwrap_or(bytes.len())
                };
                if value_end > k {
                    out.push_str(&text[segment..start]);
                    out.push_str(word);
                    out.push_str(&text[i..k]);
                    out.push_str("[redacted]");
                    i = value_end;
                    segment = value_end;
                    continue;
                }
            }
        }
        if word.starts_with("eyJ") {
            // A JWT continues over dots, which are not word bytes.
            let mut jwt_end = i;
            while jwt_end < bytes.len() && (is_word_byte(bytes[jwt_end]) || bytes[jwt_end] == b'.')
            {
                jwt_end += 1;
            }
            if is_jwt(&text[start..jwt_end]) {
                out.push_str(&text[segment..start]);
                out.push_str("[redacted]");
                i = jwt_end;
                segment = jwt_end;
                continue;
            }
        }
    }
    out.push_str(&text[segment..]);
    out
}

/// E-mail addresses become `[e-mail]`.
fn redact_emails(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut segment = 0;
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'@'
            && (bytes[i - 1].is_ascii_alphanumeric()
                || matches!(bytes[i - 1], b'.' | b'_' | b'-' | b'+'))
        {
            let mut start = i;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric()
                    || matches!(bytes[start - 1], b'.' | b'_' | b'-' | b'+'))
            {
                start -= 1;
            }
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'.' | b'-'))
            {
                end += 1;
            }
            let domain = &bytes[i + 1..end];
            // A dot in the domain, a TLD of at least two letters: `example.com` yes, `localhost` no.
            let valid = domain.len() >= 4
                && domain.contains(&b'.')
                && bytes[end - 1].is_ascii_alphabetic()
                && bytes[end - 2] != b'.';
            if valid {
                out.push_str(&text[segment..start]);
                out.push_str("[e-mail]");
                i = end;
                segment = end;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[segment..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            version: "Hucflix 9".into(),
            system: "linux x86_64".into(),
            cores: vec![
                "Azahar (Noah-81/azahar-romp v2127.1-romp3)".into(),
                "Snes9x (2026-12-01)".into(),
            ],
            vulkan_available: true,
            graphics_choices: vec![("Nintendo 3DS".into(), false)],
            fallback: Fallback::None,
            fast_forward: 3,
            romm: Romm::Reachable,
            last_save_sync: Some("Today 14:02".into()),
            last_save_error: None,
            nuzlocke: Nuzlocke::Sent {
                at: "Today 14:30".into(),
                ok: true,
            },
        }
    }

    #[test]
    fn the_block_names_every_part_of_the_snapshot() {
        let text = block(&snapshot());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "── Rompagnons diagnostic ──");
        assert_eq!(lines.last(), Some(&"── End of diagnostic ──"));
        assert!(text.contains("Version: Hucflix 9"));
        assert!(text.contains("System: linux x86_64"));
        assert!(text.contains("Installed cores:"));
        assert!(text.contains("  Azahar (Noah-81/azahar-romp v2127.1-romp3)"));
        assert!(text.contains("  Snes9x (2026-12-01)"));
        assert!(text.contains("Graphics: Vulkan available"));
        assert!(text.contains("Graphics choice: Nintendo 3DS = OpenGL"));
        assert!(text.contains("OpenGL fallback: none"));
        assert!(text.contains("Fast forward: x3"));
        assert!(text.contains("RomM: reachable"));
        assert!(text.contains("Last save sync: Today 14:02"));
        assert!(text.contains("Last save sync error: none"));
        assert!(text.contains("Nuzlocke tracking: last send Today 14:30, succeeded"));
    }

    #[test]
    fn an_unlimited_fast_forward_and_no_cores_say_so() {
        let mut s = snapshot();
        s.fast_forward = u8::MAX;
        s.cores.clear();
        s.graphics_choices.clear();
        s.vulkan_available = false;
        s.romm = Romm::Unreachable;
        s.last_save_sync = None;
        s.last_save_error = Some("Yesterday 09:15: could not reach the server".into());
        s.nuzlocke = Nuzlocke::NotTracking;
        let text = block(&s);
        assert!(text.contains("Fast forward: unlimited"));
        assert!(text.contains("  none"));
        assert!(text.contains("Vulkan unavailable, OpenGL everywhere"));
        assert!(text.contains("RomM: server unreachable"));
        assert!(text.contains("Last save sync: never"));
        assert!(text.contains("Last save sync error: Yesterday 09:15: could not reach the server"));
        assert!(text.contains("Nuzlocke tracking: none running"));
        assert!(!text.contains("Graphics choice:"));
    }

    #[test]
    fn a_fallback_in_progress_is_named() {
        let mut s = snapshot();
        s.fallback = Fallback::Trying("Azahar".into());
        assert!(block(&s).contains("OpenGL fallback: trying Azahar now"));
        s.fallback = Fallback::RetryWaiting;
        assert!(block(&s).contains("OpenGL fallback: a game will be retried on OpenGL"));
    }

    #[test]
    fn the_home_folder_becomes_a_tilde() {
        assert_eq!(
            sanitize(
                "log in /home/noah/.local/share/Romp/romp.log",
                Some("/home/noah")
            ),
            "log in ~/.local/share/Romp/romp.log"
        );
        assert_eq!(
            sanitize(
                "two paths /home/noah/a and /home/noah/b\n",
                Some("/home/noah")
            ),
            "two paths ~/a and ~/b\n"
        );
    }

    #[test]
    fn tokens_passwords_and_cookies_are_redacted() {
        assert_eq!(
            sanitize("Authorization: Bearer abc.def.ghi", None),
            "Authorization: [redacted]"
        );
        assert_eq!(
            sanitize("token=abc123 refreshed", None),
            "token=[redacted] refreshed"
        );
        assert_eq!(sanitize("password: hunter2!", None), "password: [redacted]");
        assert_eq!(
            sanitize("Set-Cookie: session=xyz; Path=/", None),
            "Set-Cookie: [redacted]; Path=/"
        );
        assert_eq!(
            sanitize("Cookie: a=1, b=2", None),
            "Cookie: [redacted], b=2"
        );
        // A JWT, which always starts with eyJ.
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.dBjftJeZ4CVPmB92KrahXW1NHRf0";
        assert_eq!(
            sanitize(&format!("header {jwt}"), None),
            "header [redacted]"
        );
    }

    #[test]
    fn e_mail_addresses_are_redacted() {
        assert_eq!(
            sanitize("mail noah@example.com now", None),
            "mail [e-mail] now"
        );
        assert_eq!(sanitize("a.b+c@sous.domaine.fr fin", None), "[e-mail] fin");
        // Not an address: no dot in the domain.
        assert_eq!(
            sanitize("user@localhost stays", None),
            "user@localhost stays"
        );
    }

    #[test]
    fn ram_dumps_are_redacted_whole() {
        assert_eq!(
            sanitize("0x00007f12: 48 65 6c 6c 6f 00\nnext line\n", None),
            "[RAM data]\nnext line\n"
        );
        // Ordinary words are not hex dumps.
        assert_eq!(
            sanitize("Playing Super Mario 64 with azahar\n", None),
            "Playing Super Mario 64 with azahar\n"
        );
    }

    #[test]
    fn everything_at_once_keeps_the_rest_of_the_line() {
        let text = "sync from /home/noah failed for noah@example.com: token=abc123\n";
        assert_eq!(
            sanitize(text, Some("/home/noah")),
            "sync from ~ failed for [e-mail]: token=[redacted]\n"
        );
    }
}
