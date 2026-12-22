//! Portable workstation preflight. No machine registration or host access.
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};

type Result<T> = std::result::Result<T, String>;

const HELP: &str = "backup-admin — workstation backup administration

  init [PROFILE.json]
  profile escrow [PROFILE.json]
  check-profile [PROFILE.json]
  enroll [SERVICE] | enroll PROFILE.json [SERVICE]
  status [PROFILE.json [SERVICE_ID]]
  maintenance [--plan [PROFILE.json [SERVICE_ID]]]
  audit [PROFILE.json [SERVICE_ID]] REVIEW.json|--interactive
  revoked [PROFILE.json [SERVICE_ID]] REVIEW.json|--interactive
  rotate-writer [PROFILE.json [SERVICE_ID]]
  evidence export|import [PROFILE.json] SERVICE_ID DIRECTORY
  compact [PROFILE.json] SERVICE_ID EVIDENCE_DIRECTORY
  compact --rehearse
  recover-host [PROFILE.json]
  recover-host --plan [PROFILE.json [SERVICE_ID]]
  recover-host PROFILE.json SERVICE_ID ARCHIVE
  doctor [--key PRIVATE_KEY | --agent-key PUBLIC_KEY] [--require-op]
  verify-entry REPOSITORY PUBLIC_KEY < authorized_keys
  self-test [--test-vault VAULT_ID]

init saves a public profile locally and in 1Password after confirmation.
profile escrow saves or verifies an existing profile without overwriting a document.
check-profile verifies agents and relay.
Omit SERVICE for active host sessions. Recovery offers a numbered selection.
The default profile is ~/.config/backup-admin/profile.json.
status and maintenance compare signed inventories without changing the baseline.
For audit or revoked, first run backup-guests maintenance on the host.
Use --interactive in place of REVIEW.json to choose holds and removals by row.
Before compact, review the signed audit, export it independently and start
backup-guests maintenance compact on the host. Expect two full data checks.
compact --rehearse uses a new local fixture only.

Run enroll on a trusted workstation with Tailscale, an SSH agent and an
interactive 1Password session. Keep vault access off the Incus host.
doctor checks local tools. Select a private key or ask the current SSH agent
to sign a test with a specific public key. No provider connection is made.
verify-entry checks a complete authorization file for one exact writer rule.
Use a repository basename such as immich-a4f39bc218d7.
self-test runs disposable Borg recovery locally. --test-vault creates and
archives a synthetic item in an explicitly selected 1Password test vault.";

fn tool(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| format!("{program} unavailable"))?;
    if !output.status.success() {
        return Err(format!("{program} check failed"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn doctor(args: &[String]) -> Result<()> {
    let mut key = None;
    let mut require_op = false;
    let mut options = args.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--key" | "--agent-key" if key.is_none() => {
                let path = options.next().ok_or("expected key path")?;
                key = Some((option == "--agent-key", path));
            }
            "--require-op" => require_op = true,
            _ => return Err(HELP.into()),
        }
    }
    let version = tool("borg", &["--version"])?;
    if version != "borg 1.4.5" {
        return Err("expected packaged Borg 1.4.5".into());
    }
    println!("Borg             1.4.5");
    tool("ssh", &["-V"])?;
    println!("OpenSSH          available");
    if let Some((agent, file)) = key {
        let path = fs::canonicalize(file).map_err(|_| "cannot locate selected key")?;
        let path = path.to_str().ok_or("invalid key path")?;
        if agent {
            tool("ssh-add", &["-T", path]).map_err(|_| "agent cannot sign with this public key")?;
        } else {
            // Permit an interactive passphrase prompt. Never print the key.
            if !Command::new("ssh-keygen")
                .args(["-y", "-f", path])
                .stdout(Stdio::null())
                .status()
                .map_err(|_| "cannot run ssh-keygen")?
                .success()
            {
                return Err("cannot open selected private key".into());
            }
        }
        let info = tool("ssh-keygen", &["-lf", path])?;
        if info.lines().count() != 1 {
            return Err("select one SSH identity".into());
        }
        println!(
            "SSH identity     {}",
            info.split_whitespace()
                .nth(1)
                .ok_or("missing fingerprint")?
        );
    } else {
        println!("SSH identity     unchecked (select --key or --agent-key)");
    }
    if tool("op", &["--version"]).is_ok() {
        if require_op {
            // Desktop integration can authorize vault requests without a whoami session.
            if !Command::new("op")
                .args(["vault", "list", "--format=json"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|_| "cannot run 1Password CLI")?
                .success()
            {
                return Err("1Password vault access failed. Run `op vault list --format=json >/dev/null` in this terminal to see the CLI error.".into());
            }
        }
        println!(
            "1Password CLI    {}",
            if require_op {
                "vault listing authorized"
            } else {
                "available, login unchecked"
            }
        );
    } else if require_op {
        return Err("1Password CLI required but unavailable".into());
    } else {
        println!("1Password CLI    optional, unavailable");
    }
    Ok(())
}

fn check_entry(repo: &str, public: &str, entries: &str) -> Result<()> {
    let (name, suffix) = repo.rsplit_once('-').ok_or("missing repository suffix")?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        || suffix.len() != 12
        || !suffix
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err("invalid repository basename".into());
    }
    let mut fields = public.split_ascii_whitespace();
    if public.lines().count() != 1 || fields.next() != Some("ssh-ed25519") {
        return Err("expected one Ed25519 public key".into());
    }
    let blob = fields.next().ok_or("missing key data")?;
    let rule = format!(
        r#"restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/{repo}" ssh-ed25519 {blob}"#
    );
    // Also check the line-wrapped representation used by port 22.
    let mut found = false;
    let mut rfc = None;
    for line in entries.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "---- BEGIN SSH2 PUBLIC KEY ----" && rfc.is_none() {
            rfc = Some(String::new());
        } else if let Some(body) = rfc.as_mut() {
            if line == "---- END SSH2 PUBLIC KEY ----" {
                if body == blob {
                    return Err("writer also registered for port 22".into());
                }
                rfc = None;
            } else if !line.contains(':') {
                body.push_str(line);
            }
        } else if line.contains(blob) {
            if found || line != rule {
                return Err("duplicate or unexpected writer authorization".into());
            }
            found = true;
        }
    }
    if !found || rfc.is_some() {
        return Err("missing writer rule or incomplete authorization file".into());
    }
    Ok(())
}

fn run(args: &[String]) -> Result<()> {
    match args {
        [] => println!("{HELP}"),
        [a] if a == "--help" || a == "-h" => println!("{HELP}"),
        [a, flag]
            if flag == "--help"
                && matches!(
                    a.as_str(),
                    "init"
                        | "profile"
                        | "check-profile"
                        | "evidence"
                        | "rotate-writer"
                        | "compact"
                        | "enroll"
                        | "status"
                        | "audit"
                        | "revoked"
                        | "recover-host"
                        | "maintenance"
                ) =>
        {
            println!("{HELP}")
        }
        [a, flag, ..] if a == "enroll" && flag == "--local" => {
            return Err("run enroll PROFILE.json SERVICE on a trusted workstation".into());
        }
        [a, rest @ ..]
            if (a == "compact" && (rest == ["--rehearse"] || matches!(rest.len(), 2 | 3)))
                || (a == "rotate-writer" && rest.len() <= 2)
                || (a == "profile" && matches!(rest.len(), 1 | 2) && rest[0] == "escrow")
                || (a == "evidence"
                    && matches!(rest.len(), 3 | 4)
                    && matches!(rest[0].as_str(), "export" | "import"))
                || (matches!(a.as_str(), "init" | "check-profile") && rest.len() <= 1)
                || (a == "status" && rest.len() <= 2)
                || (a == "maintenance"
                    && (rest.is_empty() || (rest.len() <= 3 && rest[0] == "--plan")))
                || (matches!(a.as_str(), "audit" | "revoked") && (1..=3).contains(&rest.len()))
                || (a == "enroll" && rest.len() <= 2)
                || (a == "recover-host"
                    && match rest {
                        [] => true,
                        [flag, ..] if flag == "--plan" => rest.len() <= 3,
                        [path, ..] => !path.starts_with('-') && matches!(rest.len(), 1 | 3),
                    }) =>
        {
            use std::os::unix::process::CommandExt;
            let script = option_env!("ADMIN_ENROLL").ok_or("use the Nix package for enrollment")?;
            let error = Command::new("python3")
                .args(["-IS", script])
                .arg(a)
                .args(rest)
                .env(
                    "BACKUP_ADMIN_BINARY",
                    env::current_exe().map_err(|_| "cannot locate CLI")?,
                )
                .exec();
            return Err(error.to_string());
        }
        [a, rest @ ..] if a == "doctor" => doctor(rest)?,
        [a, repo, key] if a == "verify-entry" => {
            let path = Path::new(key);
            let public = fs::read_to_string(path).map_err(|_| "cannot read public key")?;
            tool("ssh-keygen", &["-lf", key])?;
            let mut entries = String::new();
            io::stdin()
                .take(1_048_577)
                .read_to_string(&mut entries)
                .map_err(|_| "cannot read authorization file")?;
            if entries.len() > 1_048_576 {
                return Err("authorization file too large".into());
            }
            check_entry(repo, &public, &entries)?;
            println!(
                "One exact restricted entry found in supplied file. Server behavior unchecked."
            );
        }
        [a, rest @ ..] if a == "self-test" => {
            let script = option_env!("ADMIN_DRILL").ok_or("use the Nix package for self-test")?;
            if !Command::new("python3")
                .args(["-IS", script])
                .args(rest)
                .status()
                .map_err(|_| "cannot start synthetic drill")?
                .success()
            {
                return Err("synthetic drill failed".into());
            }
        }
        _ => return Err(HELP.into()),
    }
    Ok(())
}

fn main() {
    if let Err(error) = run(&env::args().skip(1).collect::<Vec<_>>()) {
        eprintln!("backup-admin: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_host_local_enrollment_before_accessing_credentials() {
        let args = ["enroll", "--local", "profile.json", "app"].map(String::from);
        assert!(run(&args).unwrap_err().contains("trusted workstation"));
    }

    #[test]
    fn reject_duplicate_and_wrong_path() {
        let key = "ssh-ed25519 AAAAtest";
        let path = "app-123456abcdef";
        let rule = format!(
            r#"restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/{path}" {key}"#
        );
        assert!(check_entry(path, key, &rule).is_ok());
        for invalid in [format!("{rule}\n{key}"),format!("{rule}\n{rule}"), rule.replace("--append-only ",""),rule.replace(path,"other"),format!("{rule}\n---- BEGIN SSH2 PUBLIC KEY ----\nAAAA\ntest\n---- END SSH2 PUBLIC KEY ----")] {
            assert!(check_entry(path,key,&invalid).is_err());
        }
    }
}
