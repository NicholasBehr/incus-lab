//! GitHub is the release authority. Match the signed workflow, immutable source
//! and originating Actions run before consuming any manifest or guest bytes.
use crate::protocol::*;
use std::os::unix::fs::PermissionsExt;

const REPOSITORY: &str = "NicholasBehr/incus-lab";

fn revision(value: &str) -> Result<&str> {
    require(
        matches!(value.len(), 40 | 64),
        "Expected a full Git revision",
    )?;
    hexid(value, value.len())
}

fn verify_run(results: &Value, repo: &str, run_id: u64) -> Result<()> {
    let prefix = format!("https://github.com/{repo}/actions/runs/{run_id}/attempts/");
    // A failed-jobs-only re-run can reuse an earlier successful build attempt.
    require(
        run_id > 0
            && list(results)?.iter().any(|entry| {
                entry["verificationResult"]["signature"]["certificate"]["runInvocationURI"]
                    .as_str()
                    .and_then(|uri| uri.strip_prefix(&prefix))
                    .is_some_and(|attempt| matches("[1-9][0-9]*", attempt))
            }),
        "No verified GitHub attestation from the selected Actions run",
    )
}

fn verify(
    gh: &mut Command,
    repo: &str,
    workflow: &str,
    sha: &str,
    run_id: u64,
    payload: &[u8],
) -> Result<()> {
    revision(sha)?;
    valid("[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo)?;
    // Only this public manifest is shared with the unprivileged GitHub client.
    // Keep it read-only even when the host service sets UMask=0077.
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("subject");
    fs::write(&file, payload)?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444))?;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o711))?;
    gh.env("GH_PROMPT_DISABLED", "1")
        .args(["attestation", "verify"])
        .arg(file)
        .args([
            "--hostname",
            "github.com",
            "--repo",
            repo,
            "--signer-workflow",
            &format!("{repo}/.github/workflows/{workflow}.yml"),
            "--signer-digest",
            sha,
            "--source-ref",
            "refs/heads/main",
            "--source-digest",
            sha,
            "--deny-self-hosted-runners",
            "--format",
            "json",
        ]);
    let proof = run(gh,&[]).map_err(|e|format!("GitHub attestation verification failed for {workflow} at {sha}. Check gh authentication and attestation read access ({e})"))?;
    verify_run(&decode(proof)?, repo, run_id)
}

pub fn guest(gh: &mut Command, repo: &str, sha: &str, run_id: u64, sums: &[u8]) -> Result<()> {
    verify(gh, repo, "build-guest", sha, run_id, sums)
}

fn main_push(run: &Value) -> bool {
    run["event"] == "push"
        && run["head_branch"] == "main"
        && run["path"] == ".github/workflows/ci.yml"
        && run["repository"]["full_name"] == REPOSITORY
        && run["head_repository"]["full_name"] == REPOSITORY
}

// Advisory only. An older run keeps its original workflow run number
// when retried. Never select a release from this query.
fn newer_notice(latest: &Value, selected: &Value) -> Option<String> {
    let run = &latest["workflow_runs"][0];
    let sha = revision(run["head_sha"].as_str()?).ok()?;
    let id = run["id"].as_u64()?;
    if !main_push(run)
        || id == 0
        || selected["head_sha"] == sha
        || run["run_number"].as_u64()? <= selected["run_number"].as_u64()?
    {
        return None;
    }
    let status = match run["status"].as_str()? {
        "queued" | "requested" | "waiting" | "pending" => "is pending",
        "in_progress" => "is still running",
        "completed" if run["conclusion"] == "success" => "just completed. Run the plan again",
        "completed" => "did not succeed",
        _ => return None,
    };
    Some(format!(
        "Newer main revision {}   CI {status}\nhttps://github.com/{REPOSITORY}/actions/runs/{id}",
        &sha[..12]
    ))
}

fn main_run(runs: &Value, requested: Option<&str>) -> Result<(String, u64)> {
    let [run] = list(&runs["workflow_runs"])? else {
        return Err("No successful main CI push found for this revision".into());
    };
    let sha = revision(s(&run["head_sha"])?)?;
    let id = run["id"].as_u64().ok_or("Invalid GitHub run ID")?;
    require(
        id > 0
            && run["status"] == "completed"
            && run["conclusion"] == "success"
            && main_push(run)
            && requested.is_none_or(|x| sha == x),
        "Expected a completed, successful main CI push from the pinned repository",
    )?;
    Ok((sha.to_owned(), id))
}

fn platform(
    gh: impl Fn() -> Command,
    requested: Option<&str>,
    host: &str,
) -> Result<(String, String)> {
    let mut endpoint=format!("repos/{REPOSITORY}/actions/workflows/ci.yml/runs?branch=main&event=push&status=success&per_page=1");
    if let Some(sha) = requested {
        endpoint.push_str(&format!("&head_sha={}", revision(sha)?));
    }
    let body = run(
        gh().args(["api", "--hostname", "github.com", &endpoint]),
        &[],
    )
    .map_err(|e| {
        format!("Cannot read GitHub Actions. Check gh authentication and Actions read access ({e})")
    })?;
    let runs = decode(body)?;
    let (sha, id) = main_run(&runs, requested)?;
    if requested.is_none() {
        let latest = format!(
            "repos/{REPOSITORY}/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=1"
        );
        let read_latest = || -> Result<Value> {
            let (code, data, _) = capture(
                gh().args(["api", "--hostname", "github.com", &latest]),
                &[],
                LIMIT,
                10,
            )?;
            require(code == 0, "CI status unavailable")?;
            decode(data)
        };
        match read_latest() {
            Ok(data) => {
                if let Some(message) = newer_notice(&data, &runs["workflow_runs"][0]) {
                    println!("{message}");
                }
            }
            Err(_) => eprintln!(
                "Could not check for newer main builds. Checking the last successful release."
            ),
        }
    }
    let (code, data, _) = capture(
        gh().args([
            "release",
            "download",
            &format!("host-{sha}"),
            "--repo",
            REPOSITORY,
            "--pattern",
            "host.json",
            "--output",
            "-",
        ]),
        &[],
        16384,
        120,
    )?;
    require(
        code == 0,
        &format!("Could not download host.json from release host-{sha}"),
    )?;
    verify(&mut gh(), REPOSITORY, "build-host", &sha, id, &data)?;
    let system = system_path(&decode(data)?, host, &sha)?;
    Ok((sha, system))
}

fn system_path(body: &Value, host: &str, sha: &str) -> Result<String> {
    fields(body, "revision system")?;
    require(
        body["revision"] == sha && host == "incus-lab",
        "Unexpected host or release revision",
    )?;
    let path = s(&body["system"])?;
    valid(
        &format!("/nix/store/[a-z0-9]{{32}}-nixos-system-{host}-[A-Za-z0-9._+-]+"),
        path,
    )?;
    Ok(path.to_owned())
}

pub fn host(host: &str, requested: Option<&str>) -> Result<(String, String)> {
    platform(
        || {
            let mut cmd = Command::new("runuser");
            cmd.current_dir("/home/admin")
                .args(["-u", "admin", "--", "gh"])
                .env("GH_HOST", "github.com")
                .env("GH_PROMPT_DISABLED", "1");
            cmd
        },
        requested,
        host,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_requires_attested_host_manifest_from_successful_run() {
        let sha = "a".repeat(64);
        let repo = json!({"full_name":REPOSITORY});
        let runs = json!({"workflow_runs":[{"id":1,"repository":repo,"head_repository":repo,"head_sha":sha,"status":"completed","conclusion":"success","event":"push","path":".github/workflows/ci.yml","head_branch":"main"}]});
        let path = format!("/nix/store/{}-nixos-system-incus-lab-26.11", "x".repeat(32));
        let body = json!({"revision":sha,"system":path});
        let fake = |deny: bool| {
            let mut cmd = Command::new("sh");
            cmd.env("RUNS",runs.to_string()).env("BODY",body.to_string()).env("SHA",&sha)
                .env("DENY",deny.to_string()).args(["-c",r#"
                set -eu
                case "$1" in
                  api)
                    case "$4" in
                      *status=success*) echo "$RUNS" ;;
                      *) exit 1 ;;
                    esac ;;
                  release)
                    test "$3" = "host-$SHA" && test "$7" = host.json || exit 1
                    echo "$BODY" ;;
                  attestation)
                    test "$DENY" = false && test "$(cat "$3")" = "$BODY" || exit 1
                    test "$9" = NicholasBehr/incus-lab/.github/workflows/build-host.yml || exit 1
                    echo '[{"verificationResult":{"signature":{"certificate":{"runInvocationURI":"https://github.com/NicholasBehr/incus-lab/actions/runs/1/attempts/1"}}}}]' ;;
                  *) exit 1 ;;
                esac
                "#,"gh"]);
            cmd
        };
        assert_eq!(
            platform(|| fake(false), Some(&sha), "incus-lab").unwrap(),
            (sha.clone(), path.clone())
        );
        // Failure of the optional status lookup cannot prevent verification.
        assert_eq!(
            platform(|| fake(false), None, "incus-lab").unwrap(),
            (sha.clone(), path)
        );
        assert!(platform(|| fake(true), None, "incus-lab").is_err());
    }

    #[test]
    fn newer_ci_is_informational_only() {
        let repo = json!({"full_name":REPOSITORY});
        let older = json!({"run_number":10,"head_sha":"a".repeat(64)});
        let mut latest = json!({"workflow_runs":[{"id":42,"run_number":11,"repository":repo,"head_repository":repo,"head_sha":"b".repeat(64),"status":"in_progress","event":"push","head_branch":"main","path":".github/workflows/ci.yml"}]});
        for (state, expected) in [
            ("in_progress", "still running"),
            ("queued", "pending"),
            ("completed", "did not succeed"),
        ] {
            latest["workflow_runs"][0]["status"] = json!(state);
            let message = newer_notice(&latest, &older).unwrap();
            assert!(
                message.contains(expected)
                    && message.contains("bbbbbbbbbbbb")
                    && message.ends_with("/runs/42")
            );
            assert!(main_run(&latest, None).is_err());
        }
        for (k, v) in [
            ("run_number", json!(9)),
            ("head_sha", older["head_sha"].clone()),
            ("head_sha", json!("bad")),
            ("event", json!("pull_request")),
            ("repository", Value::Null),
        ] {
            let mut bad = latest.clone();
            bad["workflow_runs"][0][k] = v;
            assert!(newer_notice(&bad, &older).is_none());
        }
    }

    #[test]
    fn rejects_wrong_run_and_invalid_attempt() {
        for (run, attempt, ok) in [
            (42, "1", true),
            (42, "2", true),
            (43, "1", false),
            (42, "0", false),
            (42, "1/evil", false),
        ] {
            let proof = json!([{"verificationResult":{"signature":{"certificate":{"runInvocationURI":format!("https://github.com/{REPOSITORY}/actions/runs/{run}/attempts/{attempt}")}}}}]);
            assert_eq!(verify_run(&proof, REPOSITORY, 42).is_ok(), ok);
        }
    }
    #[test]
    fn pins_repository_branch_workflow_commit_and_system() {
        for len in [40, 64] {
            let sha = "b".repeat(len);
            let repo = json!({"full_name":REPOSITORY});
            let runs = json!({"workflow_runs":[{"id":1,"repository":repo,"head_repository":repo,"head_sha":sha,"status":"completed","conclusion":"success","event":"push","path":".github/workflows/ci.yml","head_branch":"main"}]});
            assert_eq!(main_run(&runs, None).unwrap(), (sha.clone(), 1));
            assert!(main_run(&runs, Some(&"a".repeat(len))).is_err());
            for key in [
                "id",
                "head_sha",
                "status",
                "path",
                "event",
                "conclusion",
                "head_branch",
                "repository",
                "head_repository",
            ] {
                let mut bad = runs.clone();
                bad["workflow_runs"][0][key] = json!("other");
                assert!(main_run(&bad, None).is_err());
            }
            let path = format!("/nix/store/{}-nixos-system-incus-lab-26.11", "x".repeat(32));
            let body = json!({"revision":sha,"system":path});
            assert_eq!(system_path(&body, "incus-lab", &sha).unwrap(), path);
            assert!(system_path(&body, "unknown", &sha).is_err());
            assert!(system_path(&body, "incus-lab", "other").is_err());
        }
    }
}
