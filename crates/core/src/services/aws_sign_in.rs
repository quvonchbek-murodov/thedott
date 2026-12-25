use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::services::timestamp;

/// Far more than these files have.
const CONFIG_LIMIT: u64 = 1024 * 1024;
const TOKEN_LIMIT: u64 = 64 * 1024;
/// Before this, there is no reason to think of the end.
const SHOWN: Duration = Duration::from_secs(30 * 60);
const MINUTE: u64 = 60;
const HASH_LENGTH: usize = 20;

unsafe extern "C" {
    /// Part of macOS, so that no library is needed for it.
    fn CC_SHA1(data: *const c_void, length: u32, hash: *mut u8) -> *mut u8;
}

/// How long the sign-in of a profile holds, as far as this Mac knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInEnd {
    /// The profile doesn’t use IAM Identity Center.
    NotUsed,
    /// AWS renews it without asking, until a time that only AWS knows.
    Unknown,
    /// Nobody has signed in, or they have signed out.
    Missing,
    At(SystemTime),
}

/// What the user should know about the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInWarning {
    MinutesLeft(u64),
    SignedOut,
}

/// The sign-in of a profile with IAM Identity Center.
#[derive(Clone, Debug)]
pub struct SignIn {
    pub profile: String,
    pub end: SignInEnd,
    /// Where this is from, and when that was changed.
    files: Vec<(PathBuf, Option<SystemTime>)>,
}

impl SignIn {
    /// Reads the file with the profiles, and what the command line of AWS has left in the home folder. Blocks briefly.
    pub fn read(profile: &str, config: &Path, home: &Path) -> Self {
        // The times come first, so that a change in the meantime is noticed later.
        let mut files = vec![(config.into(), changed(config))];
        let end = match open(config, CONFIG_LIMIT).ok().and_then(|file| Login::find(profile, file)) {
            None => SignInEnd::NotUsed,
            Some(login) => {
                let token = home.join(".aws/sso/cache").join(format!("{}.json", sha1(&login.name)));
                files.push((token.clone(), changed(&token)));
                login.end(&token)
            }
        };
        Self { profile: profile.into(), end, files }
    }

    /// Whether this is what would be read again. Blocks briefly.
    pub fn is_current(&self, profile: &str, config: &Path) -> bool {
        let is_same = self.profile == profile && self.files.first().is_some_and(|(file, _)| file == config);
        is_same && self.files.iter().all(|(file, time)| changed(file) == *time)
    }

    pub fn warning(&self) -> Option<SignInWarning> {
        let end = match self.end {
            SignInEnd::NotUsed | SignInEnd::Unknown => return None,
            SignInEnd::Missing => return Some(SignInWarning::SignedOut),
            SignInEnd::At(end) => end,
        };
        match end.duration_since(SystemTime::now()) {
            Ok(left) if left > SHOWN => None,
            Ok(left) if !left.is_zero() => Some(SignInWarning::MinutesLeft(left.as_secs().div_ceil(MINUTE).max(1))),
            _ => Some(SignInWarning::SignedOut),
        }
    }
}

/// How a profile signs in.
struct Login {
    /// The name of the session, or the address in profiles of the older kind. The file with the token is named after it.
    name: String,
    /// Only a sign-in with a session is ever renewed.
    has_session: bool,
}

impl Login {
    fn find(profile: &str, mut config: impl Read) -> Option<Self> {
        let mut text = Vec::new();
        // What is cut off could belong to this profile.
        if config.read_to_end(&mut text).ok()? as u64 == CONFIG_LIMIT {
            return None;
        }
        let text = String::from_utf8_lossy(&text);
        let (mut is_wanted, mut session, mut address) = (false, None, None);
        for line in text.lines() {
            if let Some(section) = line.trim_end().strip_prefix('[') {
                let section = section.split(']').next().unwrap_or_default().trim();
                let name = section.strip_prefix("profile").filter(|rest| rest.starts_with([' ', '\t']));
                is_wanted = match name {
                    Some(name) => name.trim().trim_matches(['"', '\'']) == profile,
                    None => section == "default" && profile == "default",
                };
            // What is indented belongs to the setting above it.
            } else if is_wanted
                && !line.starts_with([' ', '\t', '#', ';'])
                && let Some((name, value)) = line.split_once(['=', ':'])
            {
                let value = value.trim();
                match name.trim().to_ascii_lowercase().as_str() {
                    // It takes the keys of a role instead, with the login of another profile.
                    "role_arn" => return None,
                    "sso_session" => session = Some(value.to_string()),
                    "sso_start_url" => address = Some(value.to_string()),
                    _ => {}
                }
            }
        }
        let has_session = session.is_some();
        let name = session.or(address).filter(|name| !name.is_empty())?;
        Some(Self { name, has_session })
    }

    fn end(&self, file: &Path) -> SignInEnd {
        let token = match open(file, TOKEN_LIMIT) {
            Ok(file) => serde_json::from_reader::<_, Token>(BufReader::new(file)),
            Err(error) if error.kind() == ErrorKind::NotFound => return SignInEnd::Missing,
            Err(_) => return SignInEnd::Unknown,
        };
        let Ok(token) = token else { return SignInEnd::Unknown };
        if self.has_session && token.can_renew() {
            return SignInEnd::Unknown;
        }
        time(&token.expires_at).map_or(SignInEnd::Unknown, SignInEnd::At)
    }
}

/// The times in the file with the token. Of the secrets beside them, it is only noted that they are there.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    expires_at: String,
    registration_expires_at: Option<String>,
    refresh_token: Option<IgnoredAny>,
    client_id: Option<IgnoredAny>,
    client_secret: Option<IgnoredAny>,
}

impl Token {
    /// Whether programs can get a new one without the user. The same is asked by the command line of AWS.
    fn can_renew(&self) -> bool {
        let has_all = self.refresh_token.is_some() && self.client_id.is_some() && self.client_secret.is_some();
        // A time that can’t be read says nothing about the end.
        let is_registered = |end: &String| time(end).is_none_or(|end| end > SystemTime::now());
        has_all && self.registration_expires_at.as_ref().is_some_and(is_registered)
    }
}

/// Reads a time in UTC, which older versions write with that at the end.
fn time(text: &str) -> Option<SystemTime> {
    let is_utc = ["Z", "UTC", "+00:00"].iter().any(|zone| text.ends_with(zone));
    let seconds = timestamp::seconds(text).filter(|_| is_utc)?;
    timestamp::system_time(seconds.try_into().ok()?)
}

fn open(file: &Path, limit: u64) -> std::io::Result<impl Read + use<>> {
    // Opening a pipe would wait for somebody to write to it.
    if !fs::metadata(file)?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(File::open(file)?.take(limit))
}

fn changed(file: &Path) -> Option<SystemTime> {
    file.metadata().and_then(|file| file.modified()).ok()
}

/// How the command line of AWS names its files. It protects nothing.
fn sha1(text: &str) -> String {
    let mut hash = [0; HASH_LENGTH];
    // SAFETY: The text is as long as said, its file is limited in length, and the hash has the space it needs.
    unsafe { CC_SHA1(text.as_ptr().cast(), text.len() as u32, hash.as_mut_ptr()) };
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}
