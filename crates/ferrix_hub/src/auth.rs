//! Non-secret GitHub CLI (`gh`) authentication status probe for Ferrix Hub.
use std::process::Command;

/// Authentication status reported by the local `gh` CLI (never exposes raw tokens).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthStatus {
    Authenticated { host: String },
    NotAuthenticated,
    CliMissing,
}

impl AuthStatus {
    /// Human-readable status summary suitable for UI or CLI output.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Authenticated { host } => format!("GitHub authenticated ({host})"),
            Self::NotAuthenticated => "GitHub CLI installed (not signed in)".into(),
            Self::CliMissing => "GitHub CLI (gh) not found".into(),
        }
    }
}

/// Probe whether `gh` CLI is installed and holds a valid GitHub session token.
/// Never logs or returns the secret token itself.
#[must_use]
pub fn detect_gh_auth() -> AuthStatus {
    let Ok(out) = Command::new("gh")
        .args(["auth", "token", "--hostname", "github.com"])
        .output()
    else {
        return AuthStatus::CliMissing;
    };
    if out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
        AuthStatus::Authenticated {
            host: "github.com".into(),
        }
    } else {
        AuthStatus::NotAuthenticated
    }
}
