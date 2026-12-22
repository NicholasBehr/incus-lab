//! All backup operations are production-only; the sole optional scope is NAME.
#[derive(Debug, PartialEq, Eq)]
pub struct Scope {
    pub name: Option<String>,
    pub plan: bool,
    pub yes: bool,
    pub wait: bool,
    pub incremental: bool,
    pub verify: bool,
    pub compare: bool,
    pub json: bool,
    pub details: bool,
    pub latest: bool,
}

pub fn scope(action: &str, args: &[String]) -> Result<Scope, String> {
    let mut result = Scope {
        name: None,
        plan: false,
        yes: false,
        wait: false,
        incremental: false,
        verify: false,
        compare: false,
        json: false,
        details: false,
        latest: false,
    };
    let mut positional = Vec::new();
    for arg in args {
        let flag = match (action, arg.as_str()) {
            ("run" | "prune", "--plan") => Some(&mut result.plan),
            ("run" | "prune", "--yes") => Some(&mut result.yes),
            ("run", "--incremental") => Some(&mut result.incremental),
            ("run" | "prune" | "verify", "--wait") => Some(&mut result.wait),
            ("verify", "--compare") => Some(&mut result.compare),
            ("history", "--verify") => Some(&mut result.verify),
            ("history" | "status", "--details") => Some(&mut result.details),
            ("history", "--latest") => Some(&mut result.latest),
            ("history" | "status", "--json") => Some(&mut result.json),
            _ if arg.starts_with('-') => return Err(format!("unsupported {action} option: {arg}")),
            _ => None,
        };
        if let Some(flag) = flag {
            if *flag {
                return Err(format!("duplicate option: {arg}"));
            }
            *flag = true;
        } else {
            positional.push(arg.as_str());
        }
    }
    if positional.len() > 1 {
        return Err(format!(
            "usage: backup-guests {action} [NAME]; backups always target prod"
        ));
    }
    if let Some(name) = positional.first() {
        if !super::name_is_safe(name) {
            return Err("invalid service name".into());
        }
        result.name = Some((*name).into());
    }
    if result.plan && result.yes {
        return Err("--plan and --yes are mutually exclusive".into());
    }
    if result.wait && !result.yes && action != "verify" {
        return Err("--wait requires --yes".into());
    }
    if result.json && result.details {
        return Err("--details and --json are mutually exclusive".into());
    }
    if result.latest && result.verify {
        return Err(
            "--latest cannot limit verification. Use history NAME --verify to check all its points"
                .into(),
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(action: &str, args: &[&str]) -> Result<Scope, String> {
        scope(
            action,
            &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
        )
    }
    #[test]
    fn full_check_can_be_scoped_without_mutation_flags() {
        assert!(
            !parse("run", &["app", "--yes", "--wait"])
                .unwrap()
                .incremental
        );
        assert!(parse("run", &["app", "--incremental"]).unwrap().incremental);
        assert!(parse("verify", &["--incremental"]).is_err());
        assert!(parse("run", &["--incremental", "--incremental"]).is_err());
        let scope = parse("verify", &["app", "--wait"]).unwrap();
        assert!(scope.wait);
        assert!(parse("verify", &["app", "--compare"]).unwrap().compare);
        assert!(parse("verify", &["--compare", "--compare"]).is_err());
        assert!(parse("run", &["--compare"]).is_err());
        assert_eq!(scope.name.as_deref(), Some("app"));
        for invalid in [
            ["app", "--yes"],
            ["app", "other"],
            ["app", "--plan"],
            ["--wait", "--wait"],
        ] {
            assert!(parse("verify", &invalid).is_err());
        }
    }
    #[test]
    fn scopes_and_approval_are_explicit_and_fail_closed() {
        for action in ["run", "history", "prune"] {
            assert!(parse(action, &[]).is_ok());
            assert_eq!(
                parse(action, &["app"]).unwrap().name.as_deref(),
                Some("app")
            );
            for args in [vec!["../app"], vec!["app", "extra"], vec!["prod", "app"]] {
                assert!(parse(action, &args).is_err());
            }
        }
        for action in ["run", "prune"] {
            assert!(parse(action, &["--yes", "--wait"]).unwrap().wait);
            assert!(parse(action, &["--plan", "--wait"]).is_err());
            assert!(parse(action, &["--yes", "--wait", "--wait"]).is_err());
            assert!(parse(action, &["--plan"]).unwrap().plan);
            assert!(parse(action, &["--yes", "app"]).unwrap().yes);
            assert!(parse(action, &["--plan", "--yes"]).is_err());
            assert!(parse(action, &["--yes", "--yes"]).is_err());
            assert!(parse(action, &["--verify"]).is_err());
        }
        assert!(parse("history", &["--json", "--verify"]).unwrap().verify);
        assert!(parse("history", &["--latest", "--details"]).is_ok());
        assert!(parse("history", &["--json", "--details"]).is_err());
        assert!(parse("history", &["--verify", "--latest"]).is_err());
        assert!(parse("history", &["--yes"]).is_err());
        assert!(parse("run", &["app", "--yes", "--wait"]).unwrap().wait);
        assert!(parse("run", &["app", "--wait"]).is_err());
    }
}
