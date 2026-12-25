use crate::services::cluster::now;
use crate::services::cluster_checks::{Finding, expiry};
use crate::services::overview::{FEW_DAYS, seconds_since_1970};

const DAY: i64 = 24 * 60 * 60;

/// Prints from when until when the user’s certificate for the cluster in `$CONTEXT` is valid, or nothing. The certificate
/// goes straight into `openssl`, because some keep their private key in the same place, and that must not get any further.
/// Lines are short for old versions of `openssl`.
pub(super) const LOOK: &str = r#"
command -v openssl >/dev/null 2>&1 || exit 0
dates() { openssl x509 -noout -startdate -enddate 2>/dev/null; }
kubectl config view --raw --minify --context="$CONTEXT" \
  -o 'jsonpath={.users[0].user.client-certificate}{"\n"}{.users[0].user.client-certificate-data}{"\n"}' \
  2>/dev/null </dev/null | {
  IFS= read -r file
  fold -w 64 | openssl base64 -d 2>/dev/null | dates && exit 0
  case $file in
    '') exit 0 ;;
    /*) ;;
    *)
      # It starts from the folder of the kubeconfig that names it. With several, that has to be a certain one.
      set -f; IFS=:; found=
      for config in ${KUBECONFIG:-$HOME/.kube/config}; do
        [ -n "$config" ] || continue
        case $config in */*) folder=${config%/*} ;; *) folder=. ;; esac
        [ -f "$folder/$file" ] && [ "$found" != "$folder/$file" ] || continue
        [ -z "$found" ] || exit 0
        found=$folder/$file
      done
      file=$found ;;
  esac
  [ -f "$file" ] && dates < "$file"
}
exit 0
"#;

/// With what the user logs in to a cluster, if that is a certificate. In seconds since 1970.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ClientCertificate {
    start: i64,
    end: i64,
}

impl ClientCertificate {
    /// Reads `notBefore=Jan  5 09:30:00 2026 GMT` and `notAfter=…`.
    pub fn read(text: &str) -> Option<Self> {
        let date = |name: &str| seconds_since_1970(text.lines().find_map(|line| line.strip_prefix(name))?);
        Some(Self { start: date("notBefore=")?, end: date("notAfter=")? })
    }

    /// When it has expired, such as `expired 2 days ago`.
    pub fn expired(&self) -> Option<String> {
        let now = now();
        (self.end <= now).then(|| expiry(self.end, now).to_lowercase())
    }

    pub fn finding(&self) -> Option<Finding> {
        let now = now();
        let few_days = FEW_DAYS * DAY;
        if self.end - now >= few_days {
            return None;
        }
        // Some logins only ever last for hours, so that nothing is wrong with it before the end.
        let is_failing = self.end <= now || self.end - self.start > few_days;
        let then = match self.end <= now {
            true => "The cluster may not accept your login any more.",
            false => "The cluster doesn’t accept your login after that.",
        };
        Some(Finding {
            is_failing,
            namespace: String::new(),
            name: "Your client certificate".into(),
            object: None,
            text: format!("{}. {then}", expiry(self.end, now)),
        })
    }
}
