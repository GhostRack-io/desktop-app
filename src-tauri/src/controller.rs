use crate::{
    process::{Failure, Result, Runner, Secret},
    store::{Operation, Settings, Store, save},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Snapshot {
        passphrase: Option<String>,
    },
    SaveSettings {
        settings: Settings,
    },
    CreateWallet {
        file: Option<PathBuf>,
        mnemonic: Option<String>,
        passphrase: Option<String>,
    },
    CreateAccount {
        file: Option<PathBuf>,
    },
    /// Puts an account key made elsewhere in the app's account key file
    /// (`ghost key import`): from `file`, or from `line`, the pasted
    /// `ghostrack-account-seed-v1:…` line, which goes to `ghost` on its
    /// standard input and nowhere else. Exactly one of the two.
    ImportAccount {
        file: Option<PathBuf>,
        line: Option<String>,
        #[serde(default)]
        replace: bool,
    },
    ActivateAccount,
    /// Asks for a GitHub sign-up claim (`ghost account signup --github
    /// --no-wait`); the app opens the claim's link itself.
    GithubSignup,
    /// Asks for a claim that links a GitHub account to this account
    /// (`ghost account link-github --no-wait`); the app opens its link.
    GithubLink,
    /// Unlinks the account's GitHub account (`ghost account unlink-github
    /// --yes`); the window confirms first.
    GithubUnlink,
    /// Reads a GitHub claim once (`ghost account github-status`).
    GithubStatus {
        claim_id: String,
    },
    PreparePayout {
        amount: String,
    },
    PreparePayoutAddress {
        address: String,
    },
    ConfirmPayout {
        id: String,
    },
    PayoutReview {
        id: String,
    },
    DiscardPayout {
        id: String,
    },
    PrepareSend {
        target: String,
        amount: String,
        memo: Option<String>,
        passphrase: Option<String>,
        purpose: String,
    },
    Broadcast {
        id: String,
    },
    PaymentStatus {
        id: String,
    },
    DiscardPayment {
        id: String,
    },
    Login,
    RevokeSessions,
    /// Draws a new website password (`ghost account set-password`), which
    /// replaces the old one and ends the website sessions it began.
    SetWebsitePassword {
        expires_in_days: Option<u32>,
    },
    /// Turns website password login off (`ghost account remove-password`).
    RemoveWebsitePassword,
    /// Saves a public SSH key on the account (`ghost account ssh-keys add`).
    AddSshKey {
        label: String,
        public_key: String,
    },
    /// Removes a saved SSH key (`ghost account ssh-keys remove`).
    RemoveSshKey {
        ssh_key_id: String,
    },
    /// Reads one public key line from a chosen file, for the add form.
    ReadPublicKeyFile {
        file: PathBuf,
    },
    InspectRestore {
        reference: String,
    },
    ApproveRestore {
        id: String,
        recovery_seed_file: Option<PathBuf>,
    },
    /// Approves a reviewed reinstall, rescue boot or SSH access reset
    /// (`ghost account approve <intent> --yes`), which needs no recovery
    /// key: Ghost signs it with the account key.
    ApproveInstanceAction {
        id: String,
    },
    /// Keeps a restore's destination whose deletion waits (`ghost instance
    /// keep`), then reviews the restore again.
    KeepRestoreDestination {
        id: String,
    },
    PrepareRotation {
        file: PathBuf,
    },
    RotateKeys {
        id: String,
    },
    ReconcileRotation {
        id: String,
    },
    ExportKey {
        kind: String,
        destination: PathBuf,
    },
    ExportReplacementKey {
        id: String,
        destination: PathBuf,
    },
    ExportRecoveryKey {
        source: PathBuf,
        destination: PathBuf,
    },
    RevealMnemonic {
        passphrase: Option<String>,
    },
}
pub struct Controller {
    pub store: Store,
    runner: Runner,
    mutation: Mutex<()>,
}
#[derive(Serialize)]
struct Outcome {
    data: Option<Value>,
    error: Option<Failure>,
}
impl Outcome {
    fn from(result: Result<Value>) -> Self {
        match result {
            Ok(v) => Self {
                data: Some(v),
                error: None,
            },
            Err(e) => Self {
                data: None,
                error: Some(e),
            },
        }
    }
}
/// Ghost's notice of the backup kept first (item 267) among `notices`.
pub fn forced_backup_notice(notices: &str) -> Option<String> {
    notices
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("Keeps a backup first"))
        .map(str::to_owned)
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
// Round bytes up to a MiB,
// then round the micro-USD charge up. Zero rates or absent sizes aren't quotes.
pub fn restore_charge(size: u64, rate: u64) -> Option<String> {
    if size == 0 || rate == 0 {
        return None;
    }
    let units = size.div_ceil(1 << 20);
    units
        .checked_mul(rate)
        .map(|v| v.div_ceil(1024).to_string())
}
/// A payout review saved by the dollar-based app: it holds micro-USD and no
/// MMX amount. It is never sent; it can only be discarded.
pub fn dollar_review(op: &crate::store::Operation) -> bool {
    op.kind == "payout"
        && !op.review["amount_microusd"].is_null()
        && op.review["amount_mmx_atomic"].is_null()
}
fn field(v: &Value, name: &str) -> Result<String> {
    v[name].as_str().map(str::to_owned).ok_or_else(|| {
        Failure::new(
            "tool_incompatible",
            format!("The tool did not return {name}."),
        )
    })
}
/// The longest expiry `ghost account set-password --expires-in` takes, in
/// days.
const MAX_WEBSITE_PASSWORD_DAYS: u32 = 3650;
/// `ghost`'s arguments for a new website password, built here from the
/// expiry alone. The JSON answer, not `--print`'s bare line, so the
/// runner reads it, and its refusals, as every other answer.
pub fn set_password_args(expires_in_days: Option<u32>) -> Result<Vec<String>> {
    let mut args = vec!["account".to_owned(), "set-password".to_owned()];
    if let Some(days) = expires_in_days {
        if !(1..=MAX_WEBSITE_PASSWORD_DAYS).contains(&days) {
            return Err(Failure::new(
                "invalid_expiry",
                "Choose an expiry of 1 to 3650 days, or none.",
            ));
        }
        args.extend(["--expires-in".to_owned(), days.to_string()]);
    }
    Ok(args)
}
const SSH_LABEL_MAX_BYTES: usize = 100;
const PUBLIC_KEY_FILE_MAX_BYTES: u64 = 16 * 1024;
const SSH_KEY_TYPES: [&str; 8] = [
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
    // Only some images take it.
    "ssh-mldsa44-ed25519",
];
/// The text of one public key line: trimmed, on one line, no private key
/// and one of the key types the website takes. Anything else is refused
/// here, so a pasted private key never reaches a command line.
pub fn public_key_line(text: &str) -> Result<String> {
    let line = text.trim();
    let typed = SSH_KEY_TYPES.iter().any(|t| {
        line.strip_prefix(t)
            .is_some_and(|rest| rest.starts_with(' '))
    });
    if line.contains(['\n', '\r']) || line.contains("PRIVATE KEY") || !typed {
        return Err(Failure::new(
            "invalid_ssh_key",
            "Paste one public key line from a *.pub file.",
        ));
    }
    Ok(line.to_owned())
}
/// `ghost`'s arguments for saving a public SSH key, built here from the
/// trimmed label and key line. The label goes in one argument,
/// `--label=<label>`: ghost's `--label` does not accept a separate value
/// that starts with a hyphen (`--label --yes` is a usage error), but its
/// `=` form takes any value. `--key` accepts a hyphen-leading value, and a
/// checked key line starts with its type anyway.
pub fn ssh_key_add_args(label: &str, public_key: &str) -> Result<Vec<String>> {
    let label = label.trim();
    if label.is_empty() || label.len() > SSH_LABEL_MAX_BYTES {
        return Err(Failure::new(
            "invalid_ssh_key",
            "Give the key a label of up to 100 bytes.",
        ));
    }
    let line = public_key_line(public_key)?;
    Ok(vec![
        "account".to_owned(),
        "ssh-keys".to_owned(),
        "add".to_owned(),
        format!("--label={label}"),
        "--key".to_owned(),
        line,
    ])
}
/// `ghost`'s arguments for removing the saved SSH key `id`.
pub fn ssh_key_remove_args(id: &str) -> Result<Vec<String>> {
    let id = Uuid::parse_str(id.trim())
        .map_err(|_| Failure::new("invalid_ssh_key", "Select a saved key."))?;
    Ok(vec![
        "account".to_owned(),
        "ssh-keys".to_owned(),
        "remove".to_owned(),
        id.to_string(),
    ])
}
/// The public key line in `file`: at most 16 KiB are read, and a file that
/// is too large, unreadable or not one public key line is refused without
/// returning any of its content.
pub fn read_public_key_file(file: &Path) -> Result<String> {
    use std::io::Read;
    let refuse = || {
        Failure::new(
            "invalid_ssh_key",
            "Choose a public key file (*.pub), not a private key.",
        )
    };
    // A regular file only: a FIFO or device would block or never end.
    if !fs::metadata(file).is_ok_and(|m| m.is_file()) {
        return Err(refuse());
    }
    let mut bytes = Vec::new();
    fs::File::open(file)
        .and_then(|f| {
            f.take(PUBLIC_KEY_FILE_MAX_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| refuse())?;
    if bytes.len() as u64 > PUBLIC_KEY_FILE_MAX_BYTES {
        return Err(refuse());
    }
    let text = String::from_utf8(bytes).map_err(|_| refuse())?;
    public_key_line(&text).map_err(|_| refuse())
}
/// The arguments that ask for a GitHub sign-up claim and print it, without
/// opening its link or waiting for the sign-in.
pub fn github_signup_args() -> Vec<String> {
    vec![
        "account".to_owned(),
        "signup".to_owned(),
        "--github".to_owned(),
        "--no-wait".to_owned(),
    ]
}
/// The arguments that ask for a claim linking a GitHub account to the
/// account, printed without opening its link or waiting.
pub fn github_link_args() -> Vec<String> {
    vec![
        "account".to_owned(),
        "link-github".to_owned(),
        "--no-wait".to_owned(),
    ]
}
/// The arguments that unlink the account's GitHub account.
pub fn github_unlink_args() -> Vec<String> {
    vec![
        "account".to_owned(),
        "unlink-github".to_owned(),
        "--yes".to_owned(),
    ]
}
/// The arguments that read the GitHub claim `claim_id` once. A claim's name
/// is 128 random bits in base64url, which may begin with a hyphen, so the
/// name follows `--` and is checked to be nothing else.
pub fn github_status_args(claim_id: &str) -> Result<Vec<String>> {
    if claim_id.is_empty()
        || claim_id.len() > 64
        || !claim_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Failure::new(
            "invalid_github_claim",
            "The GitHub claim is not valid. Start again.",
        ));
    }
    Ok(vec![
        "account".to_owned(),
        "github-status".to_owned(),
        "--".to_owned(),
        claim_id.to_owned(),
    ])
}
/// The longest account key line the app hands `ghost key import`; a key
/// line is about 70 characters, and `ghost` refuses more than 256 bytes.
const MAX_ACCOUNT_KEY_LINE: usize = 256;
/// `ghost`'s arguments and standard input for an import of the account key
/// in `file` or in `line`, exactly one of them. A file is an absolute path,
/// which never begins with a hyphen; a line goes on standard input only.
pub fn import_account_args(
    file: Option<PathBuf>,
    line: Option<Zeroizing<String>>,
    replace: bool,
) -> Result<(Vec<String>, Option<Secret>)> {
    let mut args = vec!["key".to_owned(), "import".to_owned()];
    let secret = match (file, line) {
        (Some(file), None) => {
            absolute(&file)?;
            args.extend(["--from".to_owned(), file.to_string_lossy().into_owned()]);
            None
        }
        (None, Some(line)) => {
            if line.trim().is_empty() || line.len() > MAX_ACCOUNT_KEY_LINE {
                return Err(Failure::new(
                    "invalid_input",
                    "Paste the account key line, which begins with ghostrack-account-seed-v1:.",
                ));
            }
            Some(Secret::Line(line))
        }
        _ => {
            return Err(Failure::new(
                "invalid_input",
                "Choose an account key file or paste the account key line, one of the two.",
            ));
        }
    };
    if replace {
        args.push("--replace".to_owned());
    }
    Ok((args, secret))
}
/// A claim's link, which the app opens, only when it is on the configured
/// website, as a login link must be.
pub fn claim_link(link: &str, website: &str) -> Result<Url> {
    let claim = Url::parse(link)
        .map_err(|_| Failure::new("invalid_github_claim", "The GitHub link is invalid."))?;
    let trusted = validate_url(website)?;
    if website_origin(&claim) != website_origin(&trusted)
        || !claim.username().is_empty()
        || claim.password().is_some()
    {
        return Err(Failure::new(
            "invalid_github_claim",
            "The GitHub link points away from your configured website.",
        ));
    }
    Ok(claim)
}
/// What the app shows of a new website password, once: the password and
/// its dates. The rest of the tool's answer is left behind.
fn new_password(v: &Value) -> Result<Value> {
    let password = field(v, "password")?;
    Ok(json!({
        "password": password,
        "created_at": v["created_at"],
        "expires_at": v["expires_at"],
    }))
}
fn absolute(path: &std::path::Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(Failure::new(
            "invalid_path",
            "Choose an absolute file location.",
        ));
    }
    Ok(path.to_owned())
}
pub fn ghost_default() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("GHOST_SEED_FILE").filter(|p| !p.is_empty()) {
        return absolute(&PathBuf::from(p));
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let config = config.or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| p.join(".config"))
    });
    #[cfg(windows)]
    let config = config.or_else(|| {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(".config"))
            })
    });
    config.map(|p| p.join("ghost/account.seed")).ok_or_else(|| {
        Failure::new(
            "home_unavailable",
            "Your home directory is unavailable. Select a custom account key.",
        )
    })
}
/// The app's state root for this start: `ghostrack` under the platform's
/// state directory, or `gigahost` where an earlier release left one. A machine
/// with the old root keeps using it, so pending operations and payments stay
/// where they were journaled; nothing is ever moved, copied or merged.
pub fn state_default() -> Result<PathBuf> {
    state_root(&state_parent()?)
}
fn state_parent() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(p);
    }
    let state = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(".local/state"));
    #[cfg(windows)]
    let state = state.or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(".local/state"))
            })
    });
    state.ok_or_else(|| Failure::new("home_unavailable", "Your home directory is unavailable."))
}
/// Chooses one state root in `parent`; the app never writes both.
/// - Only the old `gigahost` root holds state: keep it for good on this machine.
/// - Both do: the one holding operation journals; the new one when neither
///   does. When both do, refuse to start rather than hide pending operations.
pub fn state_root(parent: &Path) -> Result<PathBuf> {
    let new = parent.join("ghostrack");
    let old = parent.join("gigahost");
    if !holds_state(&old)? {
        return Ok(new);
    }
    if !holds_state(&new)? {
        return Ok(old);
    }
    // One folder under both names, renamed by hand and linked back.
    if let (Ok(a), Ok(b)) = (fs::canonicalize(&new), fs::canonicalize(&old))
        && a == b
    {
        return Ok(new);
    }
    match (journals(&new)?, journals(&old)?) {
        (true, true) => Err(Failure::new(
            "state_conflict",
            format!(
                "GhostRack found saved operations in both {} and {}. Keep the folder you use and move the other one elsewhere, then start GhostRack again.",
                new.display(),
                old.display()
            ),
        )),
        (false, true) => Ok(old),
        _ => Ok(new),
    }
}
/// Whether `root` holds what a start leaves there: settings, journals or the
/// transactions folder every start creates. The folder alone does not count,
/// because Windows installs each release into a folder named like its root.
fn holds_state(root: &Path) -> Result<bool> {
    match fs::metadata(root) {
        Ok(m) if m.is_dir() => {
            for name in ["settings.json", "operations.json", "transactions"] {
                if present(&root.join(name))? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Ok(_) => Ok(false),
        // A dangling symlink still names a root someone made; never pass it by.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => present(root),
        Err(e) => Err(e.into()),
    }
}
fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn journals(root: &Path) -> Result<bool> {
    if present(&root.join("operations.json"))? {
        return Ok(true);
    }
    match fs::read_dir(root.join("transactions")) {
        Ok(mut entries) => Ok(entries.next().is_some()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
/// gigahost.cloud is the website's former name and redirects to ghostrack.io
/// (2026-11-03): a link on either belongs to a website configured as either.
fn website_origin(url: &Url) -> url::Origin {
    match (url.scheme(), url.host_str(), url.port()) {
        ("https", Some("gigahost.cloud"), None) => Url::parse("https://ghostrack.io")
            .expect("a valid URL")
            .origin(),
        _ => url.origin(),
    }
}
pub fn validate_url(text: &str) -> Result<Url> {
    let url =
        Url::parse(text).map_err(|_| Failure::new("invalid_url", "Enter a full HTTPS URL."))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if (url.scheme() != "https" && !(url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Failure::new(
            "invalid_url",
            "Use HTTPS, or HTTP on localhost for development, without credentials, query, or fragment.",
        ));
    }
    Ok(url)
}
/// The website requests the desktop approves without a recovery key, from
/// Ghost's review of them: a reinstall, an SSH access reset and a rescue
/// boot.
const INSTANCE_ACTIONS: [&str; 3] = [
    "reinstall_instance",
    "reset_instance_access",
    "rescue_instance",
];
/// The refusal of a website request this app does not know how to show:
/// a kind newer than it, or a Ghost that gives no review of it.
fn newer_desktop() -> Failure {
    Failure::new(
        "unsupported_approval",
        "This approval needs a newer GhostRack desktop.",
    )
}
/// Whether Ghost's answer to `account approve` carries the approval
/// screen: its rows, a list of `{label, value}` text (at least one), and
/// what approving does below them (`review_effects`), a list of sentences.
fn review_rows(shown: &Value) -> bool {
    shown["review"].as_array().is_some_and(|rows| {
        !rows.is_empty()
            && rows
                .iter()
                .all(|row| row["label"].is_string() && row["value"].is_string())
    }) && shown["review_effects"]
        .as_array()
        .is_some_and(|sentences| sentences.iter().all(Value::is_string))
}
/// The SHA-256 of an instance action's operation as JSON, its keys in
/// order (serde_json's map sorts them). Its review keeps this instead of
/// the operation, whose cloud-init can be about a megabyte, and approving
/// compares it.
fn operation_digest(operation: &Value) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(operation).unwrap_or_default(),
    ))
}
/// The UNIX time of `text`, a UTC time as Ghost prints one
/// (`2026-11-20T12:15:00Z`, a fraction of a second ignored); None for any
/// other text.
fn utc_seconds(text: &str) -> Option<u64> {
    let (date, time) = text.strip_suffix('Z')?.split_once('T')?;
    let mut date = date.splitn(3, '-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let time = time.split_once('.').map_or(time, |(whole, _)| whole);
    let mut time = time.splitn(3, ':').map(|part| part.parse::<u64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // The days since 1970-01-01 of a proleptic Gregorian date, counted in
    // 400-year eras of years that start in March.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some(u64::try_from(days).ok()? * 86_400 + hour * 3_600 + minute * 60 + second)
}
/// Whether the request instance action review `op` shows has expired:
/// Ghost refuses to approve one that started no job.
fn review_expired(op: &Operation) -> bool {
    op.review["expires_at"]
        .as_str()
        .and_then(utc_seconds)
        .is_some_and(|expires| expires <= now())
}
/// The saved review of website request `intent` for a reinstall, rescue
/// boot or SSH access reset, from `shown`, Ghost's answer to `account
/// approve <intent>`: `{intent_id, kind, instance_id, instance_name,
/// review, review_effects, notice, expires_at, operation_sha256}`. Ghost's
/// rows of what the request sets (each pasted key by its fingerprint, data
/// by size and SHA-256), what approving does and the notice below them;
/// the operation itself only by its digest ([`operation_digest`]).
///
/// # Errors
///
/// A Ghost that gives no rows: the request is never approved unseen. An
/// instance Ghost could not read, which it then neither names nor shows,
/// nor the backup a reinstall keeps of it first.
fn instance_review(intent: &str, shown: &Value) -> Result<Value> {
    let view = shown.get("request").unwrap_or(shown);
    let instance_id = field(&view["operation"], "instance_id")?;
    // The notice that points at the review above it, where Ghost gives one;
    // else the one that says what approving does itself.
    let notice = if shown["review_notice"].is_string() {
        &shown["review_notice"]
    } else {
        &shown["notice"]
    };
    if !review_rows(shown) || !notice.is_string() {
        return Err(newer_desktop());
    }
    if !shown["instance_name"].is_string() {
        return Err(Failure::new(
            "instance_unavailable",
            "The instance could not be read. Try again.",
        ));
    }
    Ok(json!({
        "intent_id": intent,
        "kind": view["operation"]["kind"],
        "instance_id": instance_id,
        "instance_name": shown["instance_name"],
        "review": shown["review"],
        "review_effects": shown["review_effects"],
        "notice": notice,
        "expires_at": view["expires_at"],
        "operation_sha256": operation_digest(&view["operation"]),
    }))
}
pub fn approval_id(reference: &str, website: &str) -> Result<String> {
    let reference = reference.trim();
    if let Ok(id) = Uuid::parse_str(reference) {
        return Ok(id.to_string());
    }
    let url = Url::parse(reference).map_err(|_| {
        Failure::new(
            "invalid_approval",
            "Paste the approval link from GhostRack.",
        )
    })?;
    let id = if url.scheme() == "ghostrack"
        && url.host_str() == Some("approve")
        && url.path().is_empty()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
    {
        let pairs: Vec<_> = url.query_pairs().collect();
        if pairs.len() != 1 || pairs[0].0 != "intent" {
            return Err(Failure::new(
                "invalid_approval",
                "This approval link contains unsupported fields.",
            ));
        }
        pairs[0].1.to_string()
    } else {
        let trusted = validate_url(website)?;
        if website_origin(&url) != website_origin(&trusted)
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(Failure::new(
                "invalid_approval",
                "This approval link is not from your configured GhostRack website.",
            ));
        }
        url.path()
            .strip_prefix("/approvals/")
            .unwrap_or("")
            .to_string()
    };
    Uuid::parse_str(&id).map(|id| id.to_string()).map_err(|_| {
        Failure::new(
            "invalid_approval",
            "The approval link has an invalid request ID.",
        )
    })
}
fn public_money(v: &mut Value) {
    // Keep integer money fields exact across the JavaScript IPC boundary.
    match v {
        Value::Object(object) => {
            for (k, value) in object {
                if (k.contains("microusd") || k.contains("mmx_atomic")) && value.is_number() {
                    *value = Value::String(value.to_string());
                } else {
                    public_money(value);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                public_money(value);
            }
        }
        _ => (),
    }
}
fn amount(value: &Value) -> Option<u64> {
    value.as_str()?.parse().ok()
}

/// The charges shown when reviewing a restore and verified again before admission.
fn restore_creation_quote(offering: &Value, operation: &Value, kind: &Value) -> Option<Value> {
    let network = offering["network_prices"]
        .as_array()?
        .iter()
        .find(|row| row["gateway_tier"] == operation["gateway_tier"])?;
    let paid = &operation["cloud_bandwidth"];
    let bandwidth = if paid.is_null() || paid["factor"].as_u64()? <= 1 {
        None
    } else {
        Some(
            network["cloud_bandwidth_options"]
                .as_array()?
                .iter()
                .find(|offer| {
                    offer["factor"] == paid["factor"]
                        && offer["limit_mbit"] == paid["limit_mbit"]
                        && offer["extra_microusd_per_month"] == paid["extra_microusd_per_month"]
                })?,
        )
    };
    let bandwidth_price =
        bandwidth.map_or(Some(0), |offer| amount(&offer["extra_microusd_per_month"]))?;
    let disk = &operation["root_disk_bytes"];
    let (disk_adjustment, legacy_hold) = if disk.is_null() {
        (0, 0)
    } else {
        restore_disk_adjustment(offering, disk, kind)?
    };
    let apply = |price| u64::try_from(i128::from(price) + disk_adjustment).ok();
    let base = amount(&offering["base_price_microusd_per_month"])?;
    let adjusted_base = apply(base)?;
    let adjusted_full = apply(amount(
        &offering["full_utilization_price_microusd_per_month"],
    )?)?;
    let listed_hold = amount(&offering["balance_reservation_microusd"])?;
    let reservation_terms = amount(&offering["minimum_instance_reservation_microusd"])
        .zip(offering["instance_reservation_days"].as_u64());
    let reserve = if let Some((minimum, days)) = reservation_terms {
        let held = |price| {
            u64::try_from((u128::from(price) * u128::from(days)).div_ceil(30))
                .ok()
                .map(|hold| hold.max(minimum))
        };
        listed_hold
            .checked_sub(held(base)?)?
            .checked_add(held(adjusted_base.checked_add(bandwidth_price)?)?)?
    } else if disk_adjustment >= 0 && bandwidth.is_none() {
        listed_hold.checked_add(legacy_hold)?
    } else {
        return None;
    };
    // As `OfferingView::instance_reservation`: no address is held, and a home
    // gateway's base for every tier but a Dedicated IPv4's.
    let tier = &operation["gateway_tier"];
    let reserve = if offering["host_mode"] == "cloud_routed" {
        reserve.checked_sub(amount(&offering["address_microusd_per_month"])?)?
    } else if offering["host_mode"] == "home_gateway"
        && tier.is_string()
        && *tier != "shared_bandwidth"
    {
        reserve.checked_add(amount(&network["gateway_base_charge_microusd_per_month"])?)?
    } else {
        reserve
    };
    Some(json!({
        "disk": disk,
        "disk_adjustment": disk_adjustment.to_string(),
        "creation": amount(&offering["instance_creation_charge_microusd"])?.to_string(),
        "reservation": reserve.to_string(),
        "base": adjusted_base.checked_add(bandwidth_price)?.to_string(),
        "cpu": adjusted_full.checked_add(bandwidth_price)?.to_string(),
        "gateway": amount(&network["gateway_base_charge_microusd_per_month"])?.to_string(),
        "traffic": amount(&network["combined_microusd_per_tib"])?.to_string(),
        "network": network,
        "bandwidth": bandwidth,
        "reservation_terms": reservation_terms,
    }))
}

fn restore_disk_adjustment(offering: &Value, disk: &Value, kind: &Value) -> Option<(i128, u64)> {
    const GIB: u64 = 1 << 30;
    let bytes = disk.as_u64()?;
    let standard = offering["root_disk_bytes"].as_u64()?;
    if bytes == standard {
        return Some((0, 0));
    }
    if let Some(rate) = offering["root_disk_rate"].as_object() {
        let step = match offering["root_storage_backend"].as_str() {
            Some("lvm_thin") => 4 << 20,
            Some("preallocated_file") => 1 << 20,
            _ => GIB,
        };
        if !bytes.is_multiple_of(step)
            || bytes < standard.div_ceil(2)
            || bytes > standard.saturating_mul(4)
        {
            return None;
        }
        if bytes < standard {
            let floor = offering["root_disk_floors"][kind.as_str()?].as_u64()?;
            if bytes < floor {
                return None;
            }
        } else {
            let available = offering["host_storage_devices"]
                .as_array()?
                .iter()
                .filter_map(|pool| pool["root_disk_max_bytes"].as_u64())
                .max()?;
            if bytes > available {
                return None;
            }
        }
        let numerator = amount(rate.get("microusd_numerator")?)?;
        let denominator = rate.get("bytes_denominator")?.as_u64()?;
        let magnitude = u64::try_from(
            (u128::from(standard.abs_diff(bytes)) * u128::from(numerator))
                .checked_div(u128::from(denominator))?,
        )
        .ok()?;
        amount(&offering["minimum_instance_reservation_microusd"])?;
        offering["instance_reservation_days"].as_u64()?;
        return Some((
            if bytes < standard {
                -i128::from(magnitude)
            } else {
                i128::from(magnitude)
            },
            0,
        ));
    }
    let option = offering["root_disk_options"]
        .as_array()?
        .iter()
        .find(|option| option["root_disk_bytes"] == *disk)?;
    Some((
        i128::from(amount(&option["extra_microusd_per_month"])?),
        amount(&option["extra_reservation_microusd"])?,
    ))
}

impl Controller {
    pub fn new(root: PathBuf, runner: Runner) -> Result<Self> {
        Ok(Self {
            store: Store::new(root)?,
            runner,
            mutation: Mutex::new(()),
        })
    }
    fn seed(&self, s: &Settings) -> Result<PathBuf> {
        s.ghost_seed_file.clone().map_or_else(ghost_default, Ok)
    }
    async fn ghost(
        &self,
        s: &Settings,
        args: Vec<String>,
        seed: Option<PathBuf>,
        recovery: Option<PathBuf>,
        long: bool,
    ) -> Result<Value> {
        self.ghost_with_input(s, args, seed, recovery, long, None)
            .await
    }
    /// [`Self::ghost`] with `secret` on `ghost`'s standard input.
    async fn ghost_with_input(
        &self,
        s: &Settings,
        args: Vec<String>,
        seed: Option<PathBuf>,
        recovery: Option<PathBuf>,
        long: bool,
        secret: Option<Secret>,
    ) -> Result<Value> {
        let limit = Duration::from_secs(if long { 360 } else { 90 });
        self.ghost_within(s, args, seed, recovery, limit, secret, true)
            .await
            .map(|(value, _)| value)
    }
    /// [`Self::ghost_with_input`] that waits at most `limit` and also
    /// returns Ghost's notices. Without
    /// `compact`, Ghost prints JSON and the notices a person reads, such as
    /// its quote of a website request.
    #[allow(clippy::too_many_arguments)]
    async fn ghost_within(
        &self,
        s: &Settings,
        args: Vec<String>,
        seed: Option<PathBuf>,
        recovery: Option<PathBuf>,
        limit: Duration,
        secret: Option<Secret>,
        compact: bool,
    ) -> Result<(Value, String)> {
        let mut a = vec![
            if compact { "--compact" } else { "--json" }.into(),
            "--api-url".into(),
            s.api_url.clone(),
            "--seed-file".into(),
            seed.unwrap_or(self.seed(s)?).to_string_lossy().into_owned(),
        ];
        if let Some(p) = recovery {
            a.extend([
                "--recovery-seed-file".into(),
                p.to_string_lossy().into_owned(),
            ]);
        }
        a.extend(args);
        let (mut v, notices) = self
            .runner
            .run_with_notices(false, &a, secret, limit)
            .await?;
        public_money(&mut v);
        Ok((v, notices))
    }
    /// The line Ghost prints when a restore over an older instance keeps a
    /// backup of it first (item 267), with its most and its lock, read
    /// from Ghost's quote of the website request: None when it keeps none.
    async fn forced_backup(&self, s: &Settings, intent: &str) -> Result<Option<String>> {
        let args = vec!["account".into(), "approve".into(), intent.to_owned()];
        let limit = Duration::from_secs(90);
        let (_, notices) = self
            .ghost_within(s, args, None, None, limit, None, false)
            .await?;
        Ok(forced_backup_notice(&notices))
    }
    async fn wallet(
        &self,
        s: &Settings,
        args: Vec<String>,
        path: Option<PathBuf>,
        pass: Option<String>,
        mnemonic: Option<String>,
    ) -> Result<Value> {
        let mut a = vec![
            "--json".into(),
            "--rpc".into(),
            s.rpc_url.clone(),
            "--account".into(),
            s.account_index.to_string(),
            "--num-addresses".into(),
            s.num_addresses.to_string(),
        ];
        if let Some(path) = path {
            a.extend(["--file".into(), path.to_string_lossy().into_owned()]);
        }
        let secret = if pass.is_some() || mnemonic.is_some() {
            a.push("--input-stdin".into());
            Some(Secret::Json(json!({"passphrase":pass,"mnemonic":mnemonic})))
        } else {
            None
        };
        a.extend(args);
        self.runner.run(true, &a, secret, false).await
    }
    async fn wallet_path(&self, s: &Settings) -> Result<PathBuf> {
        if let Some(p) = &s.wallet_file {
            return absolute(p);
        }
        let list = self
            .wallet(s, vec!["list".into()], None, None, None)
            .await?;
        let wallets = list["wallets"]
            .as_array()
            .ok_or_else(|| Failure::new("tool_incompatible", "Could not discover wallets."))?;
        let chosen = wallets.iter().find(|w| w["active"] == true).or_else(|| {
            if wallets.len() == 1 {
                wallets.first()
            } else {
                None
            }
        });
        chosen
            .map(|w| field(w, "wallet_file").map(PathBuf::from))
            .unwrap_or_else(|| {
                Err(Failure::new(
                    "wallet_missing",
                    "Create a wallet or select your existing wallet in Settings.",
                ))
            })
    }
    fn op(&self, s: &Settings, kind: &str) -> Result<Operation> {
        Ok(Operation {
            id: Uuid::new_v4().to_string(),
            kind: kind.into(),
            state: "prepared".into(),
            created_at: now(),
            wallet_file: s.wallet_file.clone(),
            wallet_account: s.account_index,
            wallet_digest: None,
            wallet_address: None,
            ghost_seed_file: Some(self.seed(s)?),
            rpc_url: s.rpc_url.clone(),
            api_url: s.api_url.clone(),
            transaction_id: None,
            confirmations: None,
            digest: None,
            review: json!({}),
            intent_id: None,
            replacement_seed_file: None,
            account_memo: None,
            account_epoch: None,
            job_id: None,
        })
    }
    pub async fn dispatch(&self, request: Request) -> Result<Value> {
        // Reads can continue during a restore. Every mutation, including settings
        // and journal transitions, is serialized in this single app instance.
        if let Request::Snapshot { passphrase } = request {
            return self.snapshot(passphrase).await;
        }
        let _guard = self.mutation.lock().await;
        let mut s = self.store.settings()?;
        match request {
            Request::Snapshot { .. } => unreachable!(),
            Request::PreparePayout { amount } => self.prepare_payout(&s, &amount, None).await,
            Request::PreparePayoutAddress { address } => self.prepare_payout(&s, "", Some(address)).await,
            Request::ConfirmPayout { id } => self.confirm_payout(&s, &id).await,
            Request::PayoutReview { id } => {
                let op = self.store.get(&id)?;
                if !["payout", "payout_address"].contains(&op.kind.as_str()) {
                    return Err(Failure::new("payout_state", "Select a saved payout review."));
                }
                Ok(json!(op))
            }
            Request::DiscardPayout { id } => {
                let mut op = self.store.get(&id)?;
                let discardable = ["prepared", "failed"].contains(&op.state.as_str())
                    || (dollar_review(&op) && ["submitting", "uncertain"].contains(&op.state.as_str()));
                if !["payout", "payout_address"].contains(&op.kind.as_str()) || !discardable {
                    return Err(Failure::new("payout_state", "Only an unsent or refused payout review can be discarded."));
                }
                op.state = "discarded".into();
                Ok(json!(self.store.put(op)?))
            }
            Request::SaveSettings { settings } => {
                for p in [&settings.wallet_file, &settings.ghost_seed_file]
                    .into_iter()
                    .flatten()
                    .chain(settings.recovery_seed_files.iter())
                {
                    absolute(p)?;
                }
                for u in [&settings.rpc_url, &settings.api_url, &settings.website_url] {
                    validate_url(u)?;
                }
                if !(1..=10).contains(&settings.num_addresses)
                    || !["system", "light", "dark"].contains(&settings.theme.as_str())
                {
                    return Err(Failure::new(
                        "invalid_settings",
                        "Choose a supported theme and 1 to 10 wallet addresses.",
                    ));
                }
                self.store.save_settings(&settings)?;
                Ok(json!(settings))
            }
            Request::CreateWallet {
                file,
                mnemonic,
                passphrase,
            } => {
                let mut args = vec![
                    if mnemonic.is_some() {
                        "import"
                    } else {
                        "create"
                    }
                    .into(),
                ];
                if passphrase.is_some() {
                    args.push("--with-passphrase".into());
                }
                let path = file.or_else(|| s.wallet_file.clone());
                if let Some(p) = &path {
                    absolute(p)?;
                }
                let v = self.wallet(&s, args, path, passphrase, mnemonic).await?;
                s.wallet_file = Some(PathBuf::from(field(&v, "wallet_file")?));
                self.store.save_settings(&s)?;
                Ok(v)
            }
            Request::CreateAccount { file } => {
                let path = file.unwrap_or(self.seed(&s)?);
                absolute(&path)?;
                let v = self
                    .ghost(
                        &s,
                        vec![
                            "key".into(),
                            "generate".into(),
                            "--output".into(),
                            path.to_string_lossy().into_owned(),
                        ],
                        Some(path.clone()),
                        None,
                        false,
                    )
                    .await?;
                s.ghost_seed_file = Some(path);
                self.store.save_settings(&s)?;
                Ok(v)
            }
            Request::ImportAccount {
                file,
                line,
                replace,
            } => {
                // The line is the account key itself: it is moved into a
                // buffer zeroized on drop at once, and no failure here
                // repeats it.
                let line = line.map(Zeroizing::new);
                let (args, secret) = import_account_args(file, line, replace)?;
                let path = self.seed(&s)?;
                absolute(&path)?;
                let v = self
                    .ghost_with_input(&s, args, Some(path.clone()), None, false, secret)
                    .await?;
                s.ghost_seed_file = Some(path);
                self.store.save_settings(&s)?;
                Ok(v)
            }
            Request::ActivateAccount => {
                self.ghost(
                    &s,
                    vec!["account".into(), "activate".into()],
                    None,
                    None,
                    false,
                )
                .await
                .map_err(|e| {
                    if e.code == "invalid_request"
                        && e.message.contains("confirmed MMX deposits total ")
                    {
                        Failure::new(
                            "activation_pending",
                            "The required MMX deposit is not confirmed yet. If you have already sent it, wait for confirmations and choose Check activation again.",
                        )
                    } else {
                        e
                    }
                })
            }
            Request::GithubSignup | Request::GithubLink => {
                let args = if matches!(request, Request::GithubSignup) {
                    github_signup_args()
                } else {
                    github_link_args()
                };
                let v = self.ghost(&s, args, None, None, false).await?;
                claim_link(&field(&v, "claim_url")?, &s.website_url)?;
                Ok(v)
            }
            Request::GithubUnlink => {
                self.ghost(&s, github_unlink_args(), None, None, false)
                    .await
            }
            Request::GithubStatus { claim_id } => {
                self.ghost(&s, github_status_args(&claim_id)?, None, None, false)
                    .await
            }
            Request::PrepareSend {
                target,
                amount,
                memo,
                passphrase,
                purpose,
            } => {
                self.prepare_send(&s, target, amount, memo, passphrase, purpose)
                    .await
            }
            Request::Broadcast { id } => self.broadcast(&s, &id).await,
            Request::PaymentStatus { id } => {
                let mut op = self.store.get(&id)?;
                let txid = op.transaction_id.clone().ok_or_else(|| {
                    Failure::new("invalid_operation", "This operation is not a payment.")
                })?;
                let mut bound = s.clone();
                bound.rpc_url = op.rpc_url.clone();
                let status = self
                    .wallet(&bound, vec!["transaction".into(), txid], None, None, None)
                    .await?;
                if ["pending", "included", "failed", "expired"]
                    .contains(&status["status"].as_str().unwrap_or(""))
                {
                    op.state = field(&status, "status")?;
                }
                op.confirmations = status["confirmations"].as_u64();
                self.store.put(op)?;
                Ok(status)
            }
            Request::DiscardPayment { id } => {
                let mut op = self.store.get(&id)?;
                if op.kind != "send" && op.kind != "top_up" && op.kind != "activation" {
                    return Err(Failure::new("invalid_operation", "This is not a payment."));
                }
                if op.state != "prepared" {
                    return Err(Failure::new(
                        "payment_submitted",
                        "Check the submitted payment status before taking further action.",
                    ));
                }
                op.state = "discarded".into();
                self.store.put(op.clone())?;
                Ok(json!(op))
            }
            Request::Login => {
                let v = self
                    .ghost(
                        &s,
                        vec!["account".into(), "login".into()],
                        None,
                        None,
                        false,
                    )
                    .await?;
                let login = Url::parse(&field(&v, "login_url")?).map_err(|_| {
                    Failure::new("invalid_login", "The website login link is invalid.")
                })?;
                let trusted = validate_url(&s.website_url)?;
                if website_origin(&login) != website_origin(&trusted)
                    || !login.username().is_empty()
                    || login.password().is_some()
                {
                    return Err(Failure::new(
                        "invalid_login",
                        "The login destination differs from your configured website.",
                    ));
                }
                Ok(v)
            }
            Request::RevokeSessions => {
                self.ghost(
                    &s,
                    vec!["account".into(), "revoke-sessions".into()],
                    None,
                    None,
                    false,
                )
                .await
            }
            Request::SetWebsitePassword { expires_in_days } => {
                let v = self
                    .ghost(&s, set_password_args(expires_in_days)?, None, None, false)
                    .await?;
                new_password(&v)
            }
            Request::RemoveWebsitePassword => {
                self.ghost(
                    &s,
                    vec!["account".into(), "remove-password".into()],
                    None,
                    None,
                    false,
                )
                .await
            }
            Request::AddSshKey { label, public_key } => {
                self.ghost(&s, ssh_key_add_args(&label, &public_key)?, None, None, false)
                    .await
            }
            Request::RemoveSshKey { ssh_key_id } => {
                self.ghost(&s, ssh_key_remove_args(&ssh_key_id)?, None, None, false)
                    .await
            }
            Request::ReadPublicKeyFile { file } => {
                Ok(json!({"public_key": read_public_key_file(&file)?}))
            }
            Request::InspectRestore { reference } => self.inspect_restore(&s, &reference).await,
            Request::ApproveRestore {
                id,
                recovery_seed_file,
            } => self.approve_restore(&s, &id, recovery_seed_file).await,
            Request::ApproveInstanceAction { id } => self.approve_instance_action(&s, &id).await,
            Request::KeepRestoreDestination { id } => self.keep_restore_destination(&s, &id).await,
            Request::PrepareRotation { file } => {
                absolute(&file)?;
                let old = self
                    .ghost(&s, vec!["account".into(), "show".into()], None, None, false)
                    .await?;
                let generated = self
                    .ghost(
                        &s,
                        vec![
                            "key".into(),
                            "generate".into(),
                            "--output".into(),
                            file.to_string_lossy().into_owned(),
                        ],
                        Some(file.clone()),
                        None,
                        false,
                    )
                    .await?;
                let mut op = self.op(&s, "rotation")?;
                op.replacement_seed_file = Some(file);
                op.review = json!({"account":old,"replacement":generated});
                self.store.put(op.clone())?;
                Ok(json!(op))
            }
            Request::RotateKeys { id } => {
                let mut op = self.store.get(&id)?;
                if op.kind != "rotation"
                    || !["prepared", "uncertain", "submitting"].contains(&op.state.as_str())
                {
                    return Err(Failure::new(
                        "rotation_state",
                        "Check this rotation's saved status before retrying.",
                    ));
                }
                self.check_account_binding(&s, &op).await?;
                if op.state != "prepared" {
                    // First check whether a lost response already activated the
                    // replacement. Only an unactivated replacement account permits
                    // another migration, with the same reviewed account key.
                    match self.finish_rotation(&mut s, &mut op).await {
                        Ok(account) => return Ok(account),
                        Err(e) if matches!(e.code.as_str(), "account_not_activated" | "unknown_account") => {}
                        Err(e) => return Err(e),
                    }
                }
                self.check_replacement(&s, &op).await?;
                let current = self
                    .ghost(&s, vec!["account".into(), "show".into()], None, None, false)
                    .await?;
                if current["account_alias"] != op.review["account"]["account_alias"]
                    || current["key_epoch"] != op.review["account"]["key_epoch"]
                {
                    return Err(Failure::new(
                        "account_changed",
                        "The account or its keys changed. Review a new rotation.",
                    ));
                }
                let path = op.replacement_seed_file.clone().ok_or_else(|| {
                    Failure::new("rotation_state", "The replacement key is missing.")
                })?;
                op.state = "submitting".into();
                self.store.put(op.clone())?;
                let result = self
                    .ghost(
                        &s,
                        vec![
                            "account".into(),
                            "migrate-seed".into(),
                            "--new-seed-file".into(),
                            path.to_string_lossy().into_owned(),
                            "--yes".into(),
                        ],
                        op.ghost_seed_file.clone(),
                        None,
                        false,
                    )
                    .await;
                match result {
                    Ok(_) => self.finish_rotation(&mut s, &mut op).await,
                    Err(e) => {
                        op.state = "uncertain".into();
                        self.store.put(op)?;
                        Err(e)
                    }
                }
            }
            Request::ReconcileRotation { id } => {
                let mut op = self.store.get(&id)?;
                if op.kind != "rotation" {
                    return Err(Failure::new(
                        "invalid_operation",
                        "This is not a key rotation.",
                    ));
                }
                if self.seed(&s)? != op.replacement_seed_file.clone().unwrap_or_default() {
                    self.check_account_binding(&s, &op).await?;
                }
                self.finish_rotation(&mut s, &mut op).await
            }
            Request::ExportKey { kind, destination } => {
                absolute(&destination)?;
                let source = match kind.as_str() {
                    "account" => self.seed(&s)?,
                    "wallet" => self.wallet_path(&s).await?,
                    _ => {
                        return Err(Failure::new(
                            "invalid_key",
                            "Select a wallet or account key.",
                        ));
                    }
                };
                self.export(&source, &destination)?;
                Ok(json!({"saved_to":destination}))
            }
            Request::ExportReplacementKey { id, destination } => {
                let op = self.store.get(&id)?;
                if op.kind != "rotation" {
                    return Err(Failure::new("invalid_operation", "Select a key rotation."));
                }
                let source = op.replacement_seed_file.ok_or_else(|| {
                    Failure::new("rotation_state", "The replacement key is missing.")
                })?;
                self.export(&source, &destination)?;
                Ok(json!({"saved_to":destination}))
            }
            Request::ExportRecoveryKey {
                source,
                destination,
            } => {
                if !s.recovery_seed_files.contains(&source) {
                    return Err(Failure::new(
                        "invalid_key",
                        "Select a registered older account key.",
                    ));
                }
                self.export(&source, &destination)?;
                Ok(json!({"saved_to":destination}))
            }
            Request::RevealMnemonic { passphrase } => {
                let path = self.wallet_path(&s).await?;
                self.wallet(
                    &s,
                    vec!["get".into(), "mnemonic".into()],
                    Some(path),
                    passphrase,
                    None,
                )
                .await
            }
        }
    }
    fn export(&self, source: &std::path::Path, destination: &std::path::Path) -> Result<()> {
        absolute(destination)?;
        if fs::metadata(source)?.len() > 65536 {
            return Err(Failure::new(
                "key_file_invalid",
                "The selected key file is too large.",
            ));
        }
        let bytes = Zeroizing::new(fs::read(source)?);
        save(destination, &bytes, true)
    }
    fn signed_sources(&self, op: &Operation) -> Option<Vec<String>> {
        let bytes = fs::read(self.store.transaction(&op.id).ok()?).ok()?;
        if Some(hex::encode(Sha256::digest(&bytes))) != op.digest {
            return None;
        }
        let tx: Value = serde_json::from_slice(&bytes).ok()?;
        let mut owners = vec![tx["sender"].as_str()?.to_owned()];
        for input in tx["inputs"].as_array()? {
            owners.push(input["address"].as_str()?.to_owned());
        }
        Some(owners)
    }
    async fn provider_balance(&self, s: &Settings) -> Result<Value> {
        let balance = self
            .ghost(
                s,
                vec!["provider".into(), "balance".into()],
                None,
                None,
                false,
            )
            .await?;
        if balance.is_null() {
            return Err(Failure::new(
                "provider_missing",
                "There are no provider earnings yet. Rent out a server on GhostRack to start earning.",
            ));
        }
        Ok(balance)
    }
    async fn prepare_payout(
        &self,
        s: &Settings,
        amount: &str,
        address: Option<String>,
    ) -> Result<Value> {
        let requested = crate::payouts::amount_mmx_atomic(amount)?;
        let address = address.map(|a| a.trim().to_owned());
        if address
            .as_ref()
            .is_some_and(|a| !crate::payouts::valid_address(a))
        {
            return Err(Failure::new(
                "invalid_payout_address",
                "Enter a valid MMX address. Check the entire address for typing errors.",
            ));
        }
        let (balance, account, keys) = tokio::try_join!(
            self.provider_balance(s),
            self.ghost(s, vec!["account".into(), "show".into()], None, None, false),
            self.ghost(s, vec!["key".into(), "inspect".into()], None, None, false)
        )?;
        let alias = field(&account, "account_alias")?;
        let kind = if address.is_some() {
            "payout_address"
        } else {
            "payout"
        };
        if self.store.operations()?.iter().any(|op| {
            op.kind == kind
                && !dollar_review(op)
                && op.api_url == s.api_url
                && op.review["account_alias"] == alias
                && ["prepared", "submitting", "uncertain"].contains(&op.state.as_str())
        }) {
            return Err(Failure::new(
                "payout_pending",
                "Review the saved request before preparing another. An uncertain request must be retried using the same saved review.",
            ));
        }
        let mut op = self.op(s, kind)?;
        op.account_memo = Some(field(&keys, "deposit_memo")?);
        op.review = json!({"account_alias":alias,"previous_address":balance["payout_address"]});
        if let Some(address) = address {
            op.review["address"] = json!(address);
        } else {
            let destination = balance["payout_address"]
                .as_str()
                .filter(|a| crate::payouts::valid_address(a))
                .ok_or_else(|| {
                    Failure::new(
                        "payout_address_required",
                        "Set your payout address before requesting a payout.",
                    )
                })?;
            let available = field(&balance, "available_payout_mmx_atomic")?
                .parse::<i64>()
                .unwrap_or(0)
                .max(0) as u64;
            let amount = requested.unwrap_or(available);
            if amount == 0 || amount > available {
                return Err(Failure::new(
                    "invalid_payout_amount",
                    format!(
                        "Choose an amount above zero and no more than {} MMX available now.",
                        crate::payouts::mmx(available)
                    ),
                ));
            }
            op.review["address"] = json!(destination);
            op.review["amount_mmx_atomic"] = json!(amount.to_string());
        }
        Ok(json!(self.store.put(op)?))
    }
    async fn confirm_payout(&self, s: &Settings, id: &str) -> Result<Value> {
        let mut op = self.store.get(id)?;
        if !["payout", "payout_address"].contains(&op.kind.as_str())
            || !["prepared", "submitting", "uncertain", "complete"].contains(&op.state.as_str())
        {
            return Err(Failure::new(
                "payout_state",
                "This saved payout request cannot be submitted.",
            ));
        }
        if dollar_review(&op) && op.state != "complete" {
            return Err(Failure::new(
                "payout_review_outdated",
                if ["prepared", "failed"].contains(&op.state.as_str()) {
                    "This review is in dollars. Discard it and review a new payout in MMX."
                } else {
                    "This saved request is in dollars. If it is not in your payout history, discard it and review a new payout in MMX."
                },
            ));
        }
        self.check_account_binding(s, &op).await?;
        let (account, keys) = tokio::try_join!(
            self.ghost(s, vec!["account".into(), "show".into()], None, None, false),
            self.ghost(s, vec!["key".into(), "inspect".into()], None, None, false)
        )?;
        if account["account_alias"] != op.review["account_alias"]
            || Some(field(&keys, "deposit_memo")?) != op.account_memo
        {
            return Err(Failure::new(
                "account_changed",
                "Select the account key used for this payout review before continuing.",
            ));
        }
        if op.state == "complete" {
            return Ok(json!(op));
        }
        let address = field(&op.review, "address")?;
        if op.kind == "payout_address" || op.state == "prepared" {
            let balance = self.provider_balance(s).await?;
            if op.kind == "payout_address" && balance["payout_address"] == address {
                op.state = "complete".into();
                return Ok(json!(self.store.put(op)?));
            }
            if balance["payout_address"] != op.review["previous_address"] {
                if op.kind == "payout_address" {
                    op.state = "failed".into();
                    self.store.put(op)?;
                }
                return Err(Failure::new(
                    "payout_address_changed",
                    "The payout address changed. Close this review, discard it, and review the current address again.",
                ));
            }
            if op.kind == "payout" {
                let amount = field(&op.review, "amount_mmx_atomic")?
                    .parse::<u64>()
                    .map_err(|_| {
                        Failure::new("payout_state", "The saved payout amount is invalid.")
                    })?;
                let available = field(&balance, "available_payout_mmx_atomic")?
                    .parse::<i64>()
                    .unwrap_or(0)
                    .max(0) as u64;
                if amount > available {
                    return Err(Failure::new(
                        "payout_balance_changed",
                        "The reviewed amount is no longer available. Close and discard this review, then refresh your earnings.",
                    ));
                }
            }
        }
        if op.kind == "payout"
            && op.state != "prepared"
            && now().saturating_sub(
                op.review["first_requested_at"]
                    .as_u64()
                    .unwrap_or(op.created_at),
            ) >= 30 * 86400
        {
            return Err(Failure::new(
                "payout_retry_expired",
                "This saved request is too old to retry safely. Check payout history and contact GhostRack support before requesting the amount again.",
            ));
        }
        let args = if op.kind == "payout_address" {
            vec!["provider".into(), "set-payout-address".into(), address]
        } else {
            vec![
                "provider".into(),
                "payout".into(),
                "--amount".into(),
                crate::payouts::mmx(
                    field(&op.review, "amount_mmx_atomic")?
                        .parse::<u64>()
                        .map_err(|_| {
                            Failure::new("payout_state", "The saved payout amount is invalid.")
                        })?,
                ),
                "--idempotency-key".into(),
                op.id.clone(),
            ]
        };
        if op.state == "prepared" {
            op.review["first_requested_at"] = json!(now());
        }
        let retry = op.state != "prepared";
        op.state = "submitting".into();
        self.store.put(op.clone())?;
        let result = self
            .ghost(s, args, None, None, false)
            .await
            .and_then(|value| {
                if op.kind == "payout"
                    && value["payout_id"]
                        .as_str()
                        .is_none_or(|id| Uuid::parse_str(id).is_err())
                {
                    Err(Failure::new(
                        "tool_incompatible",
                        "The payout response is incomplete.",
                    ))
                } else {
                    Ok(value)
                }
            });
        match result {
            Ok(value) => {
                op.review["result"] = value;
                op.state = "complete".into();
                Ok(json!(self.store.put(op)?))
            }
            Err(error) => {
                op.state = if !retry && error.rejected && error.code != "idempotency_key_reused" {
                    "failed"
                } else {
                    "uncertain"
                }
                .into();
                let uncertain = op.state == "uncertain";
                self.store.put(op)?;
                Err(crate::payouts::request_error(error, uncertain))
            }
        }
    }
    async fn snapshot(&self, passphrase: Option<String>) -> Result<Value> {
        let s = self.store.settings()?;
        let wallets = Outcome::from(
            self.wallet(&s, vec!["list".into()], None, passphrase.clone(), None)
                .await,
        );
        let path = self.wallet_path(&s).await.ok();
        let wallet = if let Some(p) = &path {
            let (addresses, balance, history) = tokio::join!(
                self.wallet(
                    &s,
                    vec!["addresses".into()],
                    Some(p.clone()),
                    passphrase.clone(),
                    None
                ),
                self.wallet(
                    &s,
                    vec!["balance".into()],
                    Some(p.clone()),
                    passphrase.clone(),
                    None
                ),
                self.wallet(
                    &s,
                    vec!["history".into()],
                    Some(p.clone()),
                    passphrase,
                    None
                )
            );
            json!({"file":p,"addresses":Outcome::from(addresses),"balance":Outcome::from(balance),"history":Outcome::from(history)})
        } else {
            Value::Null
        };
        let seed = self.seed(&s)?;
        let keys = if seed.exists() {
            Outcome::from(
                self.ghost(&s, vec!["key".into(), "inspect".into()], None, None, false)
                    .await,
            )
        } else {
            Outcome::from(Err(Failure::new(
                "account_key_missing",
                "Create an account key or select an existing one.",
            )))
        };
        let (account, balance, deposits, terms, provider, payouts, conversions, ssh_keys) =
            if seed.exists() {
                let (a, b, d, t, p, h, c, k) = tokio::join!(
                    self.ghost(&s, vec!["account".into(), "show".into()], None, None, false),
                    self.ghost(
                        &s,
                        vec!["account".into(), "balance".into()],
                        None,
                        None,
                        false
                    ),
                    self.ghost(
                        &s,
                        vec!["account".into(), "deposits".into()],
                        None,
                        None,
                        false
                    ),
                    self.ghost(
                        &s,
                        vec!["account".into(), "activation-terms".into()],
                        None,
                        None,
                        false
                    ),
                    self.ghost(
                        &s,
                        vec!["provider".into(), "balance".into()],
                        None,
                        None,
                        false
                    ),
                    self.ghost(
                        &s,
                        vec!["provider".into(), "payouts".into()],
                        None,
                        None,
                        false
                    ),
                    self.ghost(
                        &s,
                        vec![
                            "provider".into(),
                            "conversions".into(),
                            "--limit".into(),
                            "20".into()
                        ],
                        None,
                        None,
                        false
                    ),
                    self.ghost(
                        &s,
                        vec!["account".into(), "ssh-keys".into(), "list".into()],
                        None,
                        None,
                        false
                    )
                );
                (
                    Outcome::from(a),
                    Outcome::from(b),
                    Outcome::from(d),
                    Outcome::from(t),
                    Outcome::from(p),
                    Outcome::from(h),
                    Outcome::from(c.map(|page| page["items"].clone())),
                    Outcome::from(k),
                )
            } else {
                let missing = || {
                    Outcome::from(Err(Failure::new(
                        "account_key_missing",
                        "Set up your account key to continue.",
                    )))
                };
                (
                    missing(),
                    missing(),
                    missing(),
                    missing(),
                    missing(),
                    missing(),
                    missing(),
                    missing(),
                )
            };
        let mut operations = self.store.operations()?;
        for operation in operations.iter_mut().filter(|operation| {
            operation.kind == "restore" && operation.review.get("creation_quote").is_none()
        }) {
            let request = &operation.review["request"]["operation"];
            if request["kind"] == "create_from_backup" {
                operation.review["creation_quote"] = json!(restore_creation_quote(
                    &operation.review["destination"],
                    request,
                    &operation.review["backup"]["kind"],
                ));
            }
        }
        Ok(
            json!({"settings":s,"wallets":wallets,"wallet":wallet,"keys":keys,"ghost_seed_file":seed,"account":account,"account_balance":balance,"deposits":deposits,"activation_terms":terms,"provider_balance":provider,"payouts":payouts,"conversions":conversions,"ssh_keys":ssh_keys,"operations":operations,"refreshed_at":now()}),
        )
    }
    async fn prepare_send(
        &self,
        s: &Settings,
        mut target: String,
        amount: String,
        mut memo: Option<String>,
        passphrase: Option<String>,
        purpose: String,
    ) -> Result<Value> {
        if !["send", "top_up", "activation"].contains(&purpose.as_str()) {
            return Err(Failure::new(
                "invalid_payment",
                "Unsupported payment purpose.",
            ));
        }
        // Do not create another payment while an earlier submission is ambiguous.
        let path = self.wallet_path(s).await?;
        let digest = hex::encode(Sha256::digest(Zeroizing::new(fs::read(&path)?).as_slice()));
        // The derived address survives copies, symlinks, and key-file re-encoding.
        // It also distinguishes accounts and optional derivation passphrases.
        let address = field(
            &self
                .wallet(
                    s,
                    vec!["address".into()],
                    Some(path.clone()),
                    passphrase.clone(),
                    None,
                )
                .await?,
            "address",
        )?;
        let mut pending = Vec::new();
        for mut prior in self.store.operations()?.into_iter().filter(|op| {
            op.transaction_id.is_some()
                && [
                    "prepared",
                    "submitting",
                    "uncertain",
                    "broadcast",
                    "pending",
                ]
                .contains(&op.state.as_str())
        }) {
            // Upgrade journals written before public wallet identity was saved.
            if prior.wallet_address.is_none() {
                // A filename alone cannot identify an older payment: its file
                // may have been replaced. Only derive from verified original bytes.
                let verified = if prior.wallet_digest.as_ref() == Some(&digest) {
                    Some(path.clone())
                } else {
                    prior.wallet_file.clone().filter(|old_path| {
                        fs::read(old_path).ok().is_some_and(|bytes| {
                            Some(hex::encode(Sha256::digest(
                                Zeroizing::new(bytes).as_slice(),
                            ))) == prior.wallet_digest
                        })
                    })
                };
                let derived = if let Some(verified) = verified {
                    let mut original_settings = s.clone();
                    original_settings.account_index = prior.wallet_account;
                    original_settings.num_addresses = 10;
                    self.wallet(
                        &original_settings,
                        vec!["addresses".into()],
                        Some(verified),
                        passphrase.clone(),
                        None,
                    )
                    .await
                    .ok()
                    .and_then(|v| {
                        let addresses = v["addresses"].as_array()?;
                        let owners = self.signed_sources(&prior)?;
                        if !owners.iter().all(|owner| {
                            addresses
                                .iter()
                                .any(|address| address.as_str() == Some(owner))
                        }) {
                            return None;
                        }
                        addresses.first()?.as_str().map(str::to_owned)
                    })
                } else {
                    None
                };
                if let Some(derived) = derived {
                    prior.wallet_address = Some(derived);
                    self.store.put(prior.clone())?;
                }
                if prior.wallet_address.is_none() {
                    return Err(Failure::new(
                        "payment_identity_unknown",
                        "An older saved payment's wallet cannot be identified. Restore its original wallet and resolve the payment, or discard its draft, before preparing another.",
                    ));
                }
            }
            if prior.wallet_address.as_deref() == Some(&address) {
                pending.push(prior);
            }
        }
        if pending.iter().any(|op| op.state == "prepared") {
            return Err(Failure::new(
                "payment_draft_exists",
                "Review or discard your prepared payment before making another.",
            ));
        }
        if !pending.is_empty() {
            return Err(Failure::new(
                "payment_pending",
                "Check your pending payment before preparing another. This prevents accidental duplicate payments.",
            ));
        }
        let mut op = self.op(s, &purpose)?;
        op.wallet_file = Some(path.clone());
        op.wallet_digest = Some(digest);
        op.wallet_address = Some(address);
        if purpose != "send" {
            let terms = self
                .ghost(
                    s,
                    vec!["account".into(), "activation-terms".into()],
                    None,
                    None,
                    false,
                )
                .await?;
            target = field(&terms, "deposit_address")?;
            let keys = self
                .ghost(s, vec!["key".into(), "inspect".into()], None, None, false)
                .await?;
            memo = Some(field(&keys, "deposit_memo")?);
            op.account_memo = memo.clone();
            if purpose == "top_up" {
                let a = self
                    .ghost(s, vec!["account".into(), "show".into()], None, None, false)
                    .await?;
                if a["deposit_memo"] != keys["deposit_memo"] {
                    return Err(Failure::new(
                        "account_changed",
                        "Refresh account funding details before paying.",
                    ));
                }
                op.account_epoch = Some(a["key_epoch"].to_string());
            }
        }
        if memo.as_ref().is_some_and(|m| m.len() > 64) {
            return Err(Failure::new(
                "memo_too_long",
                "A memo can contain at most 64 UTF-8 bytes.",
            ));
        }
        let tx = self.store.transaction(&op.id)?;
        let mut args = vec![
            "send".into(),
            "--target".into(),
            target,
            "--amount".into(),
            amount,
            "--transaction".into(),
            tx.to_string_lossy().into_owned(),
        ];
        if let Some(m) = memo {
            args.extend(["--memo".into(), m]);
        }
        let review = self.wallet(s, args, Some(path), passphrase, None).await?;
        op.transaction_id = Some(field(&review, "transaction_id")?);
        op.digest = Some(hex::encode(Sha256::digest(fs::read(tx)?)));
        op.review = review;
        self.store.put(op.clone())?;
        Ok(json!(op))
    }
    async fn check_account_binding(&self, s: &Settings, op: &Operation) -> Result<()> {
        if self.seed(s)? != op.ghost_seed_file.clone().unwrap_or_default()
            || s.api_url != op.api_url
        {
            return Err(Failure::new(
                "account_changed",
                "This operation belongs to different account settings. Restore its original settings before continuing.",
            ));
        }
        Ok(())
    }
    async fn broadcast(&self, s: &Settings, id: &str) -> Result<Value> {
        let mut op = self.store.get(id)?;
        if ![
            "prepared",
            "uncertain",
            "submitting",
            "broadcast",
            "pending",
        ]
        .contains(&op.state.as_str())
            || op.transaction_id.is_none()
        {
            return Err(Failure::new(
                "payment_state",
                "This payment cannot be broadcast in its current state.",
            ));
        }
        if s.rpc_url != op.rpc_url
            || s.account_index != op.wallet_account
            || self.wallet_path(s).await? != op.wallet_file.clone().unwrap_or_default()
            || Some(hex::encode(Sha256::digest(fs::read(
                op.wallet_file.as_ref().unwrap(),
            )?)))
                != op.wallet_digest
        {
            return Err(Failure::new(
                "wallet_changed",
                "Select the original wallet and RPC before continuing this payment.",
            ));
        }
        if op.kind != "send" {
            self.check_account_binding(s, &op).await?;
            let keys = self
                .ghost(s, vec!["key".into(), "inspect".into()], None, None, false)
                .await?;
            if Some(field(&keys, "deposit_memo")?) != op.account_memo {
                return Err(Failure::new(
                    "account_changed",
                    "Account keys changed. Prepare and review a new top-up.",
                ));
            }
            if let Some(epoch) = &op.account_epoch {
                let a = self
                    .ghost(s, vec!["account".into(), "show".into()], None, None, false)
                    .await?;
                if a["key_epoch"].as_u64() != epoch.parse::<u64>().ok() {
                    return Err(Failure::new(
                        "account_changed",
                        "Account keys changed. Prepare and review a new top-up.",
                    ));
                }
            }
        }
        let tx = self.store.transaction(id)?;
        if Some(hex::encode(Sha256::digest(fs::read(&tx)?))) != op.digest {
            return Err(Failure::new(
                "payment_changed",
                "The signed payment changed. Prepare and review a new payment.",
            ));
        }
        // Repeated confirmation always submits the same saved bytes, never a
        // newly constructed transfer. Reconcile first after an ambiguous outcome.
        if op.state != "prepared" {
            let status = self
                .wallet(
                    s,
                    vec!["transaction".into(), op.transaction_id.clone().unwrap()],
                    None,
                    None,
                    None,
                )
                .await?;
            if status["status"] != "unknown" {
                op.state = field(&status, "status")?;
                op.confirmations = status["confirmations"].as_u64();
                self.store.put(op)?;
                return Ok(status);
            }
        }
        op.state = "submitting".into();
        self.store.put(op.clone())?;
        let result = self
            .wallet(
                s,
                vec![
                    "broadcast".into(),
                    "--transaction".into(),
                    tx.to_string_lossy().into_owned(),
                ],
                None,
                None,
                None,
            )
            .await;
        match result {
            Ok(v) => {
                op.state = "broadcast".into();
                self.store.put(op)?;
                Ok(v)
            }
            Err(e) => {
                op.state = if e.code == "transaction_expired" {
                    "expired"
                } else {
                    "uncertain"
                }
                .into();
                self.store.put(op)?;
                Err(e)
            }
        }
    }
    async fn inspect_restore(&self, s: &Settings, reference: &str) -> Result<Value> {
        let intent = approval_id(reference, &s.website_url)?;
        let mut request = self
            .ghost(
                s,
                vec!["account".into(), "approve".into(), intent.clone()],
                None,
                None,
                false,
            )
            .await?;
        let authoritative = request.get("request").unwrap_or(&request).clone();
        let kind = authoritative["operation"]["kind"].as_str().unwrap_or("");
        if INSTANCE_ACTIONS.contains(&kind) {
            return self.inspect_instance_action(s, intent, request).await;
        }
        if !["restore_backup", "create_from_backup"].contains(&kind) {
            return Err(newer_desktop());
        }
        let backup_id = field(&authoritative["operation"], "backup_id")?;
        Uuid::parse_str(&backup_id)
            .map_err(|_| Failure::new("invalid_approval", "The backup ID is invalid."))?;
        let mut backup = self
            .ghost(
                s,
                vec!["backup".into(), "get".into(), backup_id],
                None,
                None,
                false,
            )
            .await?;
        if backup["destination"] != "gigahost_s3"
            || !backup["recipient_key_fingerprint"].is_string()
        {
            return Err(Failure::new(
                "unsupported_approval",
                "Select an encrypted hosted backup restore.",
            ));
        }
        // Wrapped backup keys belong only in Ghost, never in the journal/UI.
        if let Some(o) = backup.as_object_mut() {
            o.remove("wrapped_data_key");
        }
        let destination = if kind == "restore_backup" {
            self.ghost(
                s,
                vec![
                    "instance".into(),
                    "get".into(),
                    field(&authoritative["operation"], "instance_id")?,
                ],
                None,
                None,
                false,
            )
            .await?
        } else {
            self.ghost(
                s,
                vec![
                    "catalog".into(),
                    "offering".into(),
                    field(&authoritative["operation"], "offering_id")?,
                ],
                None,
                None,
                false,
            )
            .await?
        };
        let account = self
            .ghost(s, vec!["account".into(), "show".into()], None, None, false)
            .await?;
        let mut recovery = Vec::new();
        for path in std::iter::once(self.seed(s)?).chain(s.recovery_seed_files.iter().cloned()) {
            if let Ok(keys) = self
                .ghost(
                    s,
                    vec!["key".into(), "inspect".into()],
                    Some(path.clone()),
                    None,
                    false,
                )
                .await
                && keys["recovery_key_fingerprint"] == backup["recipient_key_fingerprint"]
            {
                recovery.push(path);
            }
        }
        let charge = backup["size_bytes"]
            .as_u64()
            .zip(
                backup["restore_charge_microusd_per_gib"]
                    .as_str()
                    .and_then(|s| s.parse().ok()),
            )
            .and_then(|(size, rate)| restore_charge(size, rate));
        if let Some(object) = request.as_object_mut() {
            object.remove("approve_command");
        }
        // A restore over an older instance keeps a backup of it first
        // (item 267), at the renter's cost: Ghost names it in its quote.
        let forced = if kind == "restore_backup" {
            self.forced_backup(s, &intent).await?
        } else {
            None
        };
        let mut op = self.op(s, "restore")?;
        op.intent_id = Some(intent);
        let creation_quote = if kind == "create_from_backup" {
            restore_creation_quote(&destination, &authoritative["operation"], &backup["kind"])
        } else {
            None
        };
        op.review = json!({"request":authoritative,"backup":backup,"destination":destination,"creation_quote":creation_quote,"account":account,"matching_recovery_files":recovery,"restore_charge_microusd":charge,"charge_already_committed":authoritative["started_job_id"].is_string(),"forced_backup":forced});
        if authoritative["completed_job_id"].is_string() {
            op.state = "authorized".into();
            op.job_id = authoritative["completed_job_id"]
                .as_str()
                .map(str::to_owned);
        }
        self.store.put(op.clone())?;
        Ok(json!(op))
    }
    /// The review of website request `intent` for a reinstall, rescue boot
    /// or SSH access reset, from `shown`, Ghost's answer to `account
    /// approve <intent>` ([`instance_review`]), saved as an
    /// `instance_action` operation: the one this request has unless it
    /// ended, so reviewing it again replaces its review. Saved reviews of
    /// other requests that expired unsent end too.
    async fn inspect_instance_action(
        &self,
        s: &Settings,
        intent: String,
        shown: Value,
    ) -> Result<Value> {
        let view = shown.get("request").unwrap_or(&shown);
        // Ghost answers a request already carried out with the request
        // alone.
        if view["completed_job_id"].is_string() {
            return Err(Failure::new(
                "approval_state",
                "This request has already been approved.",
            ));
        }
        let review = instance_review(&intent, &shown)?;
        let seed = self.seed(s)?;
        let operations = self.store.operations()?;
        let saved = operations.iter().find(|op| {
            op.kind == "instance_action"
                && op.intent_id.as_deref() == Some(intent.as_str())
                && op.ghost_seed_file.as_ref() == Some(&seed)
                && op.api_url == s.api_url
                && !["authorized", "expired", "discarded"].contains(&op.state.as_str())
        });
        let mut op = match saved {
            Some(op) => op.clone(),
            None => {
                let mut op = self.op(s, "instance_action")?;
                op.intent_id = Some(intent);
                op
            }
        };
        for stale in operations.iter().filter(|other| {
            other.kind == "instance_action"
                && other.id != op.id
                && other.state == "prepared"
                && review_expired(other)
        }) {
            let mut stale = stale.clone();
            stale.state = "expired".into();
            self.store.put(stale)?;
        }
        op.review = review;
        self.store.put(op.clone())?;
        Ok(json!(op))
    }
    /// Approves the reviewed instance action `id`: Ghost reads the request
    /// again, whose review must still be the one shown (the operation, the
    /// instance, the rows, what approving does and its notice), then
    /// `--yes` sends it, signed with the account key and without any
    /// recovery key. A changed review replaces the saved one, to be
    /// reviewed again. A request that started its job already (an approval
    /// whose answer was lost) is only finished: its approval was accepted,
    /// and what it shows now, such as the instance reinstalling, is not
    /// asked again.
    async fn approve_instance_action(&self, s: &Settings, id: &str) -> Result<Value> {
        let mut op = self.store.get(id)?;
        if op.kind != "instance_action"
            || ["authorized", "expired", "discarded"].contains(&op.state.as_str())
        {
            return Err(Failure::new(
                "approval_state",
                "This request has already been approved or is unavailable.",
            ));
        }
        self.check_account_binding(s, &op).await?;
        let intent = op
            .intent_id
            .clone()
            .ok_or_else(|| Failure::new("approval_state", "The request is missing."))?;
        // Never sent, it started no job: Ghost refuses it once it expired.
        if op.state == "prepared" && review_expired(&op) {
            op.state = "expired".into();
            self.store.put(op)?;
            return Err(Failure::new(
                "approval_expired",
                "This request has expired. Create a new one on the website.",
            ));
        }
        let fresh = self
            .ghost(
                s,
                vec!["account".into(), "approve".into(), intent.clone()],
                None,
                None,
                false,
            )
            .await?;
        let view = fresh.get("request").unwrap_or(&fresh);
        let reviewed = view["operation"].is_object()
            && op.review["operation_sha256"].as_str()
                == Some(operation_digest(&view["operation"]).as_str());
        // Carried out already, as an interrupted approval may have been.
        if view["completed_job_id"].is_string() && reviewed {
            op.state = "authorized".into();
            op.job_id = view["completed_job_id"].as_str().map(str::to_owned);
            self.store.put(op)?;
            return Ok(view.clone());
        }
        if !(view["started_job_id"].is_string() && reviewed) {
            let review = instance_review(&intent, &fresh)?;
            if review != op.review {
                op.review = review;
                self.store.put(op)?;
                return Err(Failure::new(
                    "approval_changed",
                    "The request changed. Review it again.",
                ));
            }
        }
        op.state = "authorizing".into();
        self.store.put(op.clone())?;
        let result = self
            .ghost(
                s,
                vec!["account".into(), "approve".into(), intent, "--yes".into()],
                None,
                None,
                true,
            )
            .await;
        match result {
            Ok(v) => {
                op.state = "authorized".into();
                op.job_id = v["job_id"]
                    .as_str()
                    .or_else(|| v["completed_job_id"].as_str())
                    .map(str::to_owned);
                self.store.put(op)?;
                Ok(v)
            }
            Err(e) => {
                op.state = "needs_resume".into();
                self.store.put(op)?;
                Err(e)
            }
        }
    }
    async fn keep_restore_destination(&self, s: &Settings, id: &str) -> Result<Value> {
        let op = self.store.get(id)?;
        let operation = &op.review["request"]["operation"];
        if op.kind != "restore"
            || op.state == "authorized"
            || operation["kind"] != "restore_backup"
            || !op.review["destination"]["delete_at"].is_string()
        {
            return Err(Failure::new(
                "approval_state",
                "This restore's destination is not being deleted.",
            ));
        }
        self.check_account_binding(s, &op).await?;
        let instance_id = field(operation, "instance_id")?;
        self.ghost(
            s,
            vec!["instance".into(), "keep".into(), instance_id],
            None,
            None,
            false,
        )
        .await?;
        let intent = op
            .intent_id
            .clone()
            .ok_or_else(|| Failure::new("approval_state", "The restore request is missing."))?;
        let fresh = self.inspect_restore(s, &intent).await?;
        // The new review replaces this one.
        let mut replaced = op;
        replaced.state = "discarded".into();
        self.store.put(replaced)?;
        Ok(fresh)
    }
    async fn approve_restore(
        &self,
        s: &Settings,
        id: &str,
        recovery_seed_file: Option<PathBuf>,
    ) -> Result<Value> {
        let mut op = self.store.get(id)?;
        if op.kind != "restore" || op.state == "authorized" {
            return Err(Failure::new(
                "approval_state",
                "This restore has already been authorized or is unavailable.",
            ));
        }
        self.check_account_binding(s, &op).await?;
        let account = self
            .ghost(s, vec!["account".into(), "show".into()], None, None, false)
            .await?;
        if account["account_alias"] != op.review["account"]["account_alias"]
            || account["key_epoch"] != op.review["account"]["key_epoch"]
        {
            return Err(Failure::new(
                "account_changed",
                "The account or its keys changed. Review the restore again.",
            ));
        }
        if op.review["restore_charge_microusd"].is_null() {
            return Err(Failure::new(
                "price_unavailable",
                "The restore charge is unavailable. Review the restore again.",
            ));
        }
        let intent = op.intent_id.clone().unwrap();
        let fresh = self
            .ghost(
                s,
                vec!["account".into(), "approve".into(), intent.clone()],
                None,
                None,
                false,
            )
            .await?;
        let view = fresh.get("request").unwrap_or(&fresh);
        if view["operation"] != op.review["request"]["operation"] {
            return Err(Failure::new(
                "approval_changed",
                "The restore changed. Inspect and review it again.",
            ));
        }
        // The backup kept first is accepted with the restore: it must be
        // the one reviewed. A started job has accepted it already.
        if view["operation"]["kind"] == "restore_backup" && !view["started_job_id"].is_string() {
            let forced = self.forced_backup(s, &intent).await?;
            if json!(forced) != op.review["forced_backup"] {
                return Err(Failure::new(
                    "approval_changed",
                    "The restore changed. Inspect and review it again.",
                ));
            }
        }
        // A resumed job keeps its accepted quote. Before first admission, check
        // the mutable creation/reservation and gateway prices shown in review.
        if view["operation"]["kind"] == "create_from_backup" && !view["started_job_id"].is_string()
        {
            let offering = self
                .ghost(
                    s,
                    vec![
                        "catalog".into(),
                        "offering".into(),
                        field(&view["operation"], "offering_id")?,
                    ],
                    None,
                    None,
                    false,
                )
                .await?;
            let operation = &view["operation"];
            let kind = &op.review["backup"]["kind"];
            let reviewed = restore_creation_quote(&op.review["destination"], operation, kind);
            let current = restore_creation_quote(&offering, operation, kind);
            if reviewed.is_none() || current.is_none() {
                return Err(Failure::new(
                    "price_unavailable",
                    "The new instance charges are unavailable. Inspect and review the restore again.",
                ));
            }
            if current != reviewed {
                return Err(Failure::new(
                    "price_changed",
                    "The new instance charges changed. Inspect and review the restore again.",
                ));
            }
        }
        let recovery = recovery_seed_file.or_else(|| {
            op.review["matching_recovery_files"][0]
                .as_str()
                .map(PathBuf::from)
        });
        if recovery.is_none() {
            return Err(Failure::new(
                "recovery_key_missing",
                "Select the account key that protects this hosted backup.",
            ));
        }
        if let Some(path) = &recovery {
            absolute(path)?;
            let keys = self
                .ghost(
                    s,
                    vec!["key".into(), "inspect".into()],
                    Some(path.clone()),
                    None,
                    false,
                )
                .await?;
            if keys["recovery_key_fingerprint"] != op.review["backup"]["recipient_key_fingerprint"]
            {
                return Err(Failure::new(
                    "recovery_key_mismatch",
                    "This account key does not protect the selected backup.",
                ));
            }
            // Persist the validated choice before the long authorization call,
            // so an interrupted restore can resume after restarting the app.
            let mut paths: Vec<PathBuf> =
                serde_json::from_value(op.review["matching_recovery_files"].clone())
                    .unwrap_or_default();
            paths.retain(|p| p != path);
            paths.insert(0, path.clone());
            op.review["matching_recovery_files"] = json!(paths);
            if !s.recovery_seed_files.contains(path) && self.seed(s)? != *path {
                let mut settings = s.clone();
                settings.recovery_seed_files.push(path.clone());
                self.store.save_settings(&settings)?;
            }
        }
        op.state = "authorizing".into();
        self.store.put(op.clone())?;
        let result = self
            .ghost(
                s,
                vec!["account".into(), "approve".into(), intent, "--yes".into()],
                None,
                recovery,
                true,
            )
            .await;
        match result {
            Ok(v) => {
                op.state = "authorized".into();
                op.job_id = v["job_id"]
                    .as_str()
                    .or_else(|| v["completed_job_id"].as_str())
                    .map(str::to_owned);
                self.store.put(op)?;
                Ok(v)
            }
            Err(e) => {
                op.state = "needs_resume".into();
                self.store.put(op)?;
                Err(e)
            }
        }
    }
    async fn finish_rotation(&self, s: &mut Settings, op: &mut Operation) -> Result<Value> {
        self.check_replacement(s, op).await?;
        let path = op
            .replacement_seed_file
            .clone()
            .ok_or_else(|| Failure::new("rotation_state", "The replacement key is missing."))?;
        let mut bound = s.clone();
        bound.api_url = op.api_url.clone();
        let account = self
            .ghost(
                &bound,
                vec!["account".into(), "show".into()],
                Some(path.clone()),
                None,
                false,
            )
            .await?;
        if account["account_alias"] != op.review["account"]["account_alias"]
            || account["deposit_memo"] != op.review["replacement"]["keys"]["deposit_memo"]
        {
            return Err(Failure::new(
                "rotation_unconfirmed",
                "The replacement account key does not yet access the original account. Keep both account keys and check again.",
            ));
        }
        if let Some(old) = &op.ghost_seed_file
            && !s.recovery_seed_files.contains(old)
        {
            s.recovery_seed_files.push(old.clone());
        }
        s.ghost_seed_file = Some(path.clone());
        // A verified rotation keeps the account and payout retry scope. Move
        // saved reviews to its replacement key without changing their request.
        for mut payout in self.store.operations()?.into_iter().filter(|p| {
            ["payout", "payout_address"].contains(&p.kind.as_str())
                && ["prepared", "submitting", "uncertain"].contains(&p.state.as_str())
                && p.api_url == op.api_url
                && p.review["account_alias"] == account["account_alias"]
        }) {
            payout.ghost_seed_file = Some(path.clone());
            payout.account_memo = Some(field(&account, "deposit_memo")?);
            self.store.put(payout)?;
        }
        self.store.save_settings(s)?;
        op.state = "complete".into();
        self.store.put(op.clone())?;
        // Draft top-ups bound to the old memo cannot be submitted after rotation.
        for mut draft in self.store.operations()?.into_iter().filter(|d| {
            d.state == "prepared"
                && ["activation", "top_up"].contains(&d.kind.as_str())
                && d.ghost_seed_file == op.ghost_seed_file
                && d.api_url == op.api_url
                && d.account_memo.as_deref() == op.review["account"]["deposit_memo"].as_str()
        }) {
            draft.state = "discarded".into();
            self.store.put(draft)?;
        }
        Ok(account)
    }
    async fn check_replacement(&self, s: &Settings, op: &Operation) -> Result<()> {
        let keys = self
            .ghost(
                s,
                vec!["key".into(), "inspect".into()],
                op.replacement_seed_file.clone(),
                None,
                false,
            )
            .await?;
        if keys != op.review["replacement"]["keys"] {
            return Err(Failure::new(
                "replacement_changed",
                "The replacement account key changed. Preserve both account keys and review a new rotation.",
            ));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{restore_creation_quote, restore_disk_adjustment, utc_seconds};

    #[test]
    fn a_discounted_restore_keeps_the_admission_network_hold() {
        let gib = 1_u64 << 30;
        for (mode, tier, address, gateway, reserve) in [
            (
                "home_gateway",
                json!("shared_bandwidth"),
                0,
                2_000_000,
                "3675000",
            ),
            ("home_gateway", json!("shared_ip"), 0, 2_000_000, "5675000"),
            (
                "home_gateway",
                json!("high_bandwidth"),
                0,
                6_000_000,
                "9675000",
            ),
            ("cloud_routed", json!(null), 1_000_000, 0, "3675000"),
            ("cloud_routed", json!("shared_ip"), 1_000_000, 0, "3675000"),
        ] {
            let offering = json!({
                "host_mode": mode,
                "root_disk_bytes": 80 * gib,
                "root_disk_floors": {"vm": 40 * gib},
                "root_disk_rate": {"microusd_numerator": "1050000", "bytes_denominator": 80 * gib},
                "address_microusd_per_month": address.to_string(),
                "base_price_microusd_per_month": "4200000",
                "full_utilization_price_microusd_per_month": "9800000",
                "balance_reservation_microusd": (4_200_000 + address).to_string(),
                "minimum_instance_reservation_microusd": "1000000",
                "instance_reservation_days": 30,
                "instance_creation_charge_microusd": "800000",
                "network_prices": [{
                    "gateway_tier": tier,
                    "gateway_base_charge_microusd_per_month": gateway.to_string(),
                    "combined_microusd_per_tib": "1500000"
                }]
            });
            let operation = json!({"gateway_tier": tier, "root_disk_bytes": 40 * gib});
            let quote = restore_creation_quote(&offering, &operation, &json!("vm")).expect("quote");
            assert_eq!(quote["base"], "3675000");
            assert_eq!(quote["reservation"], reserve, "{mode} {tier}");
        }
    }

    #[test]
    fn a_fractional_restore_checks_the_approved_disk_against_storage_terms() {
        let mib = 1_u64 << 20;
        let mut offering = json!({
            "root_storage_backend": "lvm_thin",
            "root_disk_bytes": 6400 * mib,
            "root_disk_floors": {"vm": 3200 * mib},
            "root_disk_rate": {"microusd_numerator": "2500000", "bytes_denominator": 6400 * mib},
            "minimum_instance_reservation_microusd": "1000000",
            "instance_reservation_days": 30
        });
        let vm = json!("vm");
        assert_eq!(
            restore_disk_adjustment(&offering, &json!(4800 * mib), &vm),
            Some((-625_000, 0))
        );
        assert!(restore_disk_adjustment(&offering, &json!(3277 * mib), &vm).is_none());
        offering["root_disk_bytes"] = json!(6401 * mib);
        assert_eq!(
            restore_disk_adjustment(&offering, &json!(6401 * mib), &vm),
            Some((0, 0))
        );
        assert!(restore_disk_adjustment(&offering, &json!(6404 * mib), &vm).is_none());
        offering["root_disk_bytes"] = json!(6400 * mib);
        offering["root_storage_backend"] = json!("preallocated_file");
        assert_eq!(
            restore_disk_adjustment(&offering, &json!(3277 * mib), &vm),
            Some((-1_219_921, 0))
        );
    }

    /// Ghost's UTC times, with or without a fraction of a second, and
    /// nothing else.
    #[test]
    fn utc_seconds_reads_ghosts_times() {
        assert_eq!(utc_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(utc_seconds("2000-02-29T23:59:59Z"), Some(951_868_799));
        assert_eq!(utc_seconds("2026-11-20T12:15:00Z"), Some(1_795_176_900));
        assert_eq!(
            utc_seconds("2026-11-20T12:15:00.123456Z"),
            Some(1_795_176_900)
        );
        assert_eq!(utc_seconds("2099-01-01T00:00:00Z"), Some(4_070_908_800));
        for text in [
            "",
            "2026-11-20",
            "2026-11-20T12:15:00",
            "2026-11-20T12:15:00+07:00",
            "2026-13-20T12:15:00Z",
            "1969-12-31T23:59:59Z",
            "soon",
        ] {
            assert_eq!(utc_seconds(text), None, "{text}");
        }
    }
}
