//! `fetch` into the store over HTTPS. The URL is given on the command line and never written to
//! the store; the credential reaches git only through the inline helper, which reads it from the
//! child's environment, so it is never in a URL, the store's config or argv.

use std::ffi::OsString;
use std::process::Command;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::vcs::{FetchReport, FetchedRef, RefOrId, Remote};

use super::env::{failure, success};
use super::read::{id_text, resolve};
use super::retry::{self, random_unit};
use super::{GitError, GitStore};

/// Where fetched refs go: `<FETCHED>/<remote>/heads/…`, `<FETCHED>/<remote>/tags/…` and
/// `<FETCHED>/ids/<id>`.
pub(super) const FETCHED: &str = "refs/mintswarm/fetched";

/// The inline credential helper: it answers only for `https` on the store's git host, with the
/// token from `MSW_TOKEN` in its own environment. The host comes from `MSW_GIT_HOST`, which
/// [`credential_command`] sets, never from the script's text. Each `host=` line is compared in
/// ASCII lower case (`LC_ALL=C` is fixed), with a trailing `:443` dropped, as the host is kept.
pub(super) const CREDENTIAL_HELPER: &str = r#"credential.helper=!f() { test "$1" = get || exit 0; p=; h=; while IFS= read -r l; do case "$l" in "") break;; protocol=https) p=1;; host=*) v=$(printf %s "${l#host=}" | tr '[:upper:]' '[:lower:]'); v=${v%:443}; test "$v" = "$MSW_GIT_HOST" && h=1;; esac; done; test "$p$h" = 11 && printf "username=x-access-token\npassword=%s\n" "$MSW_TOKEN"; }; f"#;

/// Fetch `wants` from `from` into the store, retrying a transient failure of `git fetch` under
/// the store's retry policy; see [`super::retry`].
pub(super) fn fetch(
    store: &GitStore,
    from: &Remote,
    wants: &[RefOrId],
    cred: Option<&Credential>,
) -> Result<FetchReport, GitError> {
    check_url(&from.url, store.allow_file)?;
    check_remote_name(&from.name)?;
    if wants.is_empty() {
        return Ok(FetchReport::default());
    }
    let mut refspecs = Vec::with_capacity(wants.len());
    let mut targets = Vec::with_capacity(wants.len());
    for want in wants {
        let (refspec, target) = match want {
            RefOrId::Ref(name) => {
                check_ref(store, name)?;
                let rest = name.strip_prefix("refs/").unwrap_or(name);
                let target = format!("{FETCHED}/{}/{rest}", from.name);
                (format!("+{name}:{target}"), target)
            }
            RefOrId::Id(id) => {
                let id = store.checked_id(id)?;
                let target = format!("{FETCHED}/ids/{id}");
                (format!("{id}:{target}"), target)
            }
        };
        refspecs.push(refspec);
        targets.push(target);
    }
    let mut args = vec![
        "fetch",
        "--no-write-fetch-head",
        "--no-tags",
        "--no-auto-gc",
        "--no-recurse-submodules",
        "--quiet",
        from.url.as_str(),
    ];
    args.extend(refspecs.iter().map(String::as_str));
    let output = retry::run(
        &store.retry,
        cred.map(|c| c.token.as_str()),
        || store.output(credential_command(store, cred, &args), "fetch"),
        random_unit,
        std::thread::sleep,
    )?;
    success("fetch", output)?;
    read_back(store, &targets)
}

/// A git command that reaches the store's git host: with the inline credential helper, the
/// credential in `MSW_TOKEN` and the host in `MSW_GIT_HOST` when a credential is given, else no
/// helper; and, in both cases, with the host's trusted root as an
/// `http.https://<host>/.sslCAInfo` option when one is set, which replaces git's default CA
/// bundle for that host's URLs only.
pub(super) fn credential_command(
    store: &GitStore,
    cred: Option<&Credential>,
    args: &[&str],
) -> Command {
    let settings = store.git_host();
    let mut config: Vec<OsString> = Vec::new();
    if let Some(ca_file) = &settings.ca_file {
        let mut item = OsString::from(format!("http.https://{}/.sslCAInfo=", settings.host));
        item.push(ca_file);
        config.push(item);
    }
    match cred {
        Some(cred) => {
            config.push(OsString::from(CREDENTIAL_HELPER));
            let mut command = store.command_with(&config, args);
            command
                .env("MSW_TOKEN", &cred.token)
                .env("MSW_GIT_HOST", settings.host.as_str());
            command
        }
        None => store.command_with(&config, args),
    }
}

/// The fetched refs, in the order of `targets`, each with the commit it ends at. Every target is
/// peeled; when any is refused, the first refusal is returned.
fn read_back(store: &GitStore, targets: &[String]) -> Result<FetchReport, GitError> {
    let mut args = vec!["for-each-ref", "--format=%(refname)%00%(objectname)"];
    args.extend(targets.iter().map(String::as_str));
    let out = store.git(args)?;
    let mut found = Vec::new();
    for line in out
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let text = String::from_utf8_lossy(line);
        let Some((name, id)) = text.split_once('\0') else {
            return Err(GitError::Parse {
                command: "for-each-ref".to_owned(),
                detail: format!("line {text:?}"),
            });
        };
        found.push((name.to_owned(), id.to_owned()));
    }
    // Peel every target before returning, so that each one that does not end at a commit is
    // deleted, not only the first.
    let peeled: Vec<Result<FetchedRef, GitError>> = targets
        .iter()
        .map(|target| {
            let (name, id) = found
                .iter()
                .find(|(name, _)| name == target)
                .ok_or_else(|| GitError::NotFound(target.clone()))?;
            Ok(FetchedRef {
                name: name.clone(),
                id: peel(store, name, id)?,
            })
        })
        .collect();
    let refs = peeled.into_iter().collect::<Result<_, _>>()?;
    Ok(FetchReport { refs })
}

/// The commit the object `id` of the fetched ref `name` ends at: the object itself, or what an
/// annotated tag peels to. A ref that ends at anything else is deleted and refused.
fn peel(store: &GitStore, name: &str, id: &str) -> Result<RevId, GitError> {
    let id = id_text(store, id.as_bytes(), "for-each-ref")?;
    let spec = format!("{id}^{{commit}}");
    let output = store.output(
        store.command(["rev-parse", "--verify", "--quiet", spec.as_str()]),
        "rev-parse",
    )?;
    match output.status.code() {
        Some(0) => {
            let commit = id_text(store, output.stdout.trim_ascii_end(), "rev-parse")?;
            resolve(store, &commit)
        }
        Some(1) => {
            store.git(["update-ref", "-d", name, id.as_str()])?;
            Err(GitError::NotCommit(name.to_owned()))
        }
        _ => Err(failure("rev-parse", &output)),
    }
}

/// Refuse any URL but `https://host/path` without userinfo, query or fragment; `file:///path`
/// also when the store allows the test-only remote.
pub(super) fn check_url(url: &str, allow_file: bool) -> Result<(), GitError> {
    let refuse = |why: &str| Err(GitError::Url(why.to_owned()));
    if url
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte == b' ')
    {
        return refuse("it holds a space or a control character");
    }
    if url.contains(['?', '#']) {
        return refuse("it has a query or a fragment");
    }
    if allow_file && url.starts_with("file:///") {
        return Ok(());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return refuse("only https:// is fetched");
    };
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        return refuse("it has no host");
    }
    if authority.contains('@') {
        return refuse("it has userinfo");
    }
    Ok(())
}

/// Refuse a remote name that cannot be one ref component.
pub(super) fn check_remote_name(name: &str) -> Result<(), GitError> {
    let ok = !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name != "ids"
        && !name.ends_with(".lock")
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(GitError::RefName(name.to_owned()))
    }
}

/// Refuse a want that is not a full, well-formed branch or tag name.
fn check_ref(store: &GitStore, name: &str) -> Result<(), GitError> {
    let refuse = || Err(GitError::RefName(name.to_owned()));
    let rest = name
        .strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"));
    if rest.is_none_or(str::is_empty) || name.contains([':', '+', '*', '\0']) {
        return refuse();
    }
    let output = store.output(
        store.command(["check-ref-format", name]),
        "check-ref-format",
    )?;
    if output.status.success() {
        Ok(())
    } else {
        refuse()
    }
}
