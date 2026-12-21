//! Helm releases and charts through the `helm` CLI, which is also how Lens drives Helm.

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use tokio::process::Command;

use crate::catalog::ClusterEntry;

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub name: String,
    pub namespace: String,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub chart: String,
    #[serde(default)]
    pub app_version: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Revision {
    pub revision: i64,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub chart: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Chart {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Repo {
    pub name: String,
    pub url: String,
}

/// A helm invocation bound to one cluster's kubeconfig and context.
#[derive(Clone)]
pub struct Helm {
    pub binary: String,
    pub entry: Option<ClusterEntry>,
}

/// `value` as a positional argument of helm, such as a release name. Release names come from the
/// cluster, where anyone who can write the release's Secret can make one up; one that starts with
/// `-` would be read as a flag (`--post-renderer` runs a program), so it is refused instead.
fn positional<'a>(value: &'a str, what: &str) -> Result<&'a str> {
    if value.is_empty() || value.starts_with('-') {
        bail!("{what} {value:?} can't be passed to helm");
    }
    Ok(value)
}

impl Helm {
    async fn run(&self, args: &[&str]) -> Result<String> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(args);
        if let Some(entry) = &self.entry {
            cmd.arg("--kubeconfig").arg(&entry.kubeconfig);
            cmd.arg("--kube-context").arg(&entry.context);
        }
        let out = cmd
            .output()
            .await
            .with_context(|| format!("running `{}` (set the helm path in Preferences)", self.binary))?;
        if !out.status.success() {
            bail!(
                "helm {}: {}",
                args.first().unwrap_or(&""),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Runs helm with these arguments as they are.
    pub async fn exec(self, args: Vec<String>) -> Result<String> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args).await
    }

    pub async fn releases(self) -> Result<Vec<Release>> {
        self.list_releases(None).await
    }

    /// An empty selection means all namespaces. A scoped request must never fall
    /// back to reading Secrets across the cluster, even when one namespace fails.
    pub async fn releases_in(self, namespaces: std::collections::BTreeSet<String>) -> Result<Vec<Release>> {
        if namespaces.is_empty() {
            return self.releases().await;
        }
        let mut releases = Vec::new();
        for namespace in namespaces {
            let rows = self
                .list_releases(Some(&namespace))
                .await
                .with_context(|| format!("listing Helm releases in namespace {namespace}"))?;
            releases.extend(rows);
        }
        releases.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(releases)
    }

    async fn list_releases(&self, namespace: Option<&str>) -> Result<Vec<Release>> {
        let mut args = vec!["list"];
        match namespace {
            Some(ns) => args.extend(["--namespace", positional(ns, "namespace")?]),
            None => args.push("--all-namespaces"),
        }
        // Helm 3 needs --all for failed and pending releases. Helm 4 rejects it.
        args.extend(["--output", "json", "--all"]);
        let text = match self.run(&args).await {
            Err(err) if err.to_string().contains("unknown flag: --all") => {
                args.pop();
                self.run(&args).await?
            }
            other => other?,
        };
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn history(self, namespace: String, name: String) -> Result<Vec<Revision>> {
        let name = positional(&name, "the release name")?;
        let namespace = positional(&namespace, "namespace")?;
        let text = self
            .run(&["history", name, "-n", namespace, "--output", "json"])
            .await?;
        let mut revisions: Vec<Revision> = serde_json::from_str(&text)?;
        revisions.reverse();
        Ok(revisions)
    }

    pub async fn values(self, namespace: String, name: String, all: bool) -> Result<String> {
        let mut args = vec![
            "get",
            "values",
            positional(&name, "the release name")?,
            "-n",
            positional(&namespace, "namespace")?,
            "--output",
            "yaml",
        ];
        if all {
            args.push("--all");
        }
        self.run(&args).await
    }

    pub async fn manifest(self, namespace: String, name: String) -> Result<String> {
        let name = positional(&name, "the release name")?;
        let namespace = positional(&namespace, "namespace")?;
        self.run(&["get", "manifest", name, "-n", namespace]).await
    }

    pub async fn notes(self, namespace: String, name: String) -> Result<String> {
        let name = positional(&name, "the release name")?;
        let namespace = positional(&namespace, "namespace")?;
        self.run(&["get", "notes", name, "-n", namespace]).await
    }

    pub async fn rollback(self, namespace: String, name: String, revision: i64) -> Result<String> {
        let name = positional(&name, "the release name")?;
        let namespace = positional(&namespace, "namespace")?;
        self.run(&["rollback", name, &revision.to_string(), "-n", namespace])
            .await
    }

    pub async fn uninstall(self, namespace: String, name: String) -> Result<String> {
        let name = positional(&name, "the release name")?;
        let namespace = positional(&namespace, "namespace")?;
        self.run(&["uninstall", name, "-n", namespace]).await
    }

    /// Applies new values to a release, keeping its current chart version.
    pub async fn upgrade_values(
        self,
        namespace: String,
        name: String,
        chart: String,
        version: String,
        values: String,
    ) -> Result<String> {
        self.upgrade(namespace, name, chart, version, values, Vec::new()).await
    }

    /// `helm upgrade` with a values file and `--set key=value` overrides on top of it.
    pub async fn upgrade(
        self,
        namespace: String,
        name: String,
        chart: String,
        version: String,
        values: String,
        set: Vec<String>,
    ) -> Result<String> {
        self.release_op("upgrade", namespace, name, chart, version, values, set, false)
            .await
    }

    /// An Istio step must finish rolling out before a later step moves traffic to it.
    pub async fn upgrade_wait(
        self,
        namespace: String,
        name: String,
        chart: String,
        version: String,
        values: String,
        set: Vec<String>,
    ) -> Result<String> {
        self.release_op("upgrade", namespace, name, chart, version, values, set, true)
            .await
    }

    pub async fn install(
        self,
        chart: String,
        version: String,
        name: String,
        namespace: String,
        values: String,
    ) -> Result<String> {
        self.install_with(chart, version, name, namespace, values, Vec::new())
            .await
    }

    /// `helm install` with a values file and `--set key=value` overrides on top of it.
    pub async fn install_with(
        self,
        chart: String,
        version: String,
        name: String,
        namespace: String,
        values: String,
        set: Vec<String>,
    ) -> Result<String> {
        self.release_op("install", namespace, name, chart, version, values, set, false)
            .await
    }

    pub async fn install_with_wait(
        self,
        chart: String,
        version: String,
        name: String,
        namespace: String,
        values: String,
        set: Vec<String>,
    ) -> Result<String> {
        self.release_op("install", namespace, name, chart, version, values, set, true)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn release_op(
        &self,
        verb: &str,
        namespace: String,
        name: String,
        chart: String,
        version: String,
        values: String,
        set: Vec<String>,
        wait: bool,
    ) -> Result<String> {
        positional(&name, "the release name")?;
        positional(&chart, "the chart")?;
        positional(&namespace, "namespace")?;
        if !version.is_empty() {
            positional(&version, "the chart version")?;
        }
        let file = write_values(&values)?;
        let path = file.to_string_lossy().into_owned();
        let mut args = release_args(verb, &name, &chart, &namespace, &version, &path, &set);
        if wait {
            args.extend(["--wait", "--wait-for-jobs", "--timeout", "10m"].map(String::from));
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = self.run(&args).await;
        let _ = std::fs::remove_file(&file);
        result
    }

    /// The manifest one template of a chart renders, such as an Istio revision tag's webhook.
    pub async fn template(
        self,
        namespace: String,
        name: String,
        chart: String,
        version: String,
        show_only: String,
        set: Vec<String>,
    ) -> Result<String> {
        positional(&name, "the release name")?;
        positional(&chart, "the chart")?;
        positional(&namespace, "namespace")?;
        positional(&show_only, "the template path")?;
        if !version.is_empty() {
            positional(&version, "the chart version")?;
        }
        let mut args = vec![
            "template".to_string(),
            name,
            chart,
            "-n".into(),
            namespace,
            "-s".into(),
            show_only,
        ];
        if !version.is_empty() {
            args.extend(["--version".into(), version]);
        }
        for s in set {
            args.extend(["--set".into(), s]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args).await
    }

    pub async fn repos(self) -> Result<Vec<Repo>> {
        match self.run(&["repo", "list", "--output", "json"]).await {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            // helm exits non-zero when no repositories are configured.
            Err(err) if err.to_string().contains("no repositories") => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    pub async fn add_repo(self, name: String, url: String) -> Result<String> {
        let name = positional(&name, "the repository name")?;
        let url = positional(&url, "the repository URL")?;
        self.run(&["repo", "add", name, url]).await?;
        self.run(&["repo", "update", name]).await
    }

    pub async fn remove_repo(self, name: String) -> Result<String> {
        let name = positional(&name, "the repository name")?;
        self.run(&["repo", "remove", name]).await
    }

    pub async fn search(self, query: String) -> Result<Vec<Chart>> {
        let mut args = vec!["search", "repo"];
        if !query.is_empty() {
            args.push(positional(&query, "the search query")?);
        }
        args.extend(["--output", "json"]);
        let text = self.run(&args).await?;
        Ok(serde_json::from_str(&text)?)
    }

    /// The `repo/chart` that a release of `chart` at `version` can be upgraded from. Helm doesn't
    /// record which repository a release came from, so it is looked up among the configured ones.
    /// When several repositories carry that chart and version there is no telling which one was
    /// used, and guessing could upgrade the release with another publisher's chart: that is an
    /// error rather than a pick.
    pub async fn resolve_chart(self, chart: String, version: String) -> Result<String> {
        // The name is read from the release, which the cluster supplies: see `positional`.
        positional(&chart, "the chart")?;
        let text = self
            .run(&["search", "repo", &chart, "--versions", "--output", "json"])
            .await?;
        let found: Vec<Chart> = serde_json::from_str(&text)?;
        pick_chart(&found, &chart, &version)
    }

    pub async fn chart_versions(self, chart: String) -> Result<Vec<Chart>> {
        positional(&chart, "the chart")?;
        let text = self
            .run(&["search", "repo", &chart, "--versions", "--output", "json"])
            .await?;
        let charts: Vec<Chart> = serde_json::from_str(&text)?;
        Ok(charts.into_iter().filter(|c| c.name == chart).collect())
    }

    pub async fn chart_readme(self, chart: String, version: String) -> Result<String> {
        let chart = positional(&chart, "the chart")?;
        let mut args = vec!["show", "readme", chart];
        if !version.is_empty() {
            args.extend(["--version", positional(&version, "the chart version")?]);
        }
        self.run(&args).await
    }

    pub async fn chart_values(self, chart: String, version: String) -> Result<String> {
        let chart = positional(&chart, "the chart")?;
        let mut args = vec!["show", "values", chart];
        if !version.is_empty() {
            args.extend(["--version", positional(&version, "the chart version")?]);
        }
        self.run(&args).await
    }
}

/// The one `repo/chart` in a `helm search repo --versions` result that holds `chart` at `version`.
fn pick_chart(found: &[Chart], chart: &str, version: &str) -> Result<String> {
    let named: Vec<&Chart> = found
        .iter()
        .filter(|c| c.name.rsplit('/').next() == Some(chart))
        .collect();
    let repos = |charts: &mut dyn Iterator<Item = &&Chart>| {
        charts
            .map(|c| c.name.clone())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let with_version = repos(&mut named.iter().filter(|c| version.is_empty() || c.version == version));
    // A version missing from every index (a stale cache, say) leaves the name alone to decide.
    let candidates = if with_version.is_empty() {
        repos(&mut named.iter())
    } else {
        with_version
    };
    let mut candidates = candidates.into_iter();
    match (candidates.next(), candidates.next()) {
        (Some(only), None) => Ok(only),
        (None, _) => bail!("chart {chart} is not in any configured Helm repository"),
        (Some(first), Some(second)) => {
            let all: Vec<String> = [first, second].into_iter().chain(candidates).collect();
            bail!(
                "chart {chart} {version} is in several repositories ({}), and Helm doesn't record which one this \
                 release came from: upgrade it with helm, naming the repository",
                all.join(", ")
            )
        }
    }
}

/// The arguments of `helm install` or `helm upgrade`. Only installs create the namespace.
fn release_args(
    verb: &str,
    name: &str,
    chart: &str,
    namespace: &str,
    version: &str,
    values_file: &str,
    set: &[String],
) -> Vec<String> {
    let mut args: Vec<String> = [verb, name, chart, "-n", namespace, "-f", values_file]
        .into_iter()
        .map(String::from)
        .collect();
    if verb == "install" {
        args.push("--create-namespace".into());
    }
    if !version.is_empty() {
        args.extend(["--version".into(), version.into()]);
    }
    for s in set {
        args.extend(["--set".into(), s.clone()]);
    }
    args
}

fn write_values(values: &str) -> Result<std::path::PathBuf> {
    let dir = std::env::temp_dir();
    let stamp = jiff::Timestamp::now().as_nanosecond();
    let path = dir.join(format!("kaleido-values-{stamp}.yaml"));
    crate::catalog::write_private(&path, values.as_bytes())?;
    Ok(path)
}

/// Splits `chart-1.2.3` (the release list's chart column) into name and version.
pub fn split_chart(chart: &str) -> (String, String) {
    let dashes = || chart.match_indices('-').map(|(i, _)| i);
    // Chart versions are SemVer, which settles names that hold a dash and a digit themselves
    // (`my-2fa-1.0.0`) and versions written with a `v` (`cert-manager-v1.13.0`). The first such
    // split wins, so pre-release versions such as `app-1.0.0-rc1` keep their tail.
    let semver = dashes().find(|&i| semver::Version::parse(chart[i + 1..].trim_start_matches('v')).is_ok());
    // Failing that, the first suffix that looks like `1.2...`, for loosely written versions.
    let split = semver.or_else(|| {
        dashes().find(|&i| {
            let rest = &chart[i + 1..];
            rest.starts_with(|c: char| c.is_ascii_digit()) && rest.contains('.')
        })
    });
    match split {
        Some(i) => (chart[..i].to_string(), chart[i + 1..].to_string()),
        None => (chart.to_string(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Chart, pick_chart, positional, release_args, split_chart};

    fn chart(name: &str, version: &str) -> Chart {
        Chart {
            name: name.into(),
            version: version.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_upgrade_chart_is_the_one_repository_with_that_version() {
        let found = [
            chart("bitnami/nginx", "15.0.0"),
            chart("bitnami/nginx", "13.2.1"),
            chart("other/nginx", "2.0.0"),
            chart("bitnami/nginx-ingress-controller", "13.2.1"),
        ];
        assert_eq!(pick_chart(&found, "nginx", "13.2.1").unwrap(), "bitnami/nginx");
        assert_eq!(pick_chart(&found, "nginx", "2.0.0").unwrap(), "other/nginx");
        // Both repositories carry the name but neither the version: no way to choose.
        assert!(pick_chart(&found, "nginx", "9.9.9").is_err());
        assert!(pick_chart(&found, "missing", "1.0.0").is_err());
        let twice = [chart("a/web", "1.0.0"), chart("b/web", "1.0.0")];
        let err = pick_chart(&twice, "web", "1.0.0").unwrap_err().to_string();
        assert!(err.contains("a/web, b/web"), "{err}");
        // A version missing from the only repository that has the chart still goes there.
        assert_eq!(pick_chart(&[chart("a/web", "2.0.0")], "web", "1.0.0").unwrap(), "a/web");
    }

    #[test]
    fn a_release_name_that_reads_as_a_flag_is_refused() {
        assert_eq!(positional("web", "the release name").unwrap(), "web");
        assert!(positional("--post-renderer=/bin/sh", "the release name").is_err());
        assert!(positional("", "the release name").is_err());
    }

    #[test]
    fn release_arguments_follow_the_verb() {
        let set = vec!["revision=canary".to_string()];
        assert_eq!(
            release_args(
                "install",
                "istiod-canary",
                "istio/istiod",
                "istio-system",
                "1.31.3",
                "/v.yaml",
                &set
            ),
            [
                "install",
                "istiod-canary",
                "istio/istiod",
                "-n",
                "istio-system",
                "-f",
                "/v.yaml",
                "--create-namespace",
                "--version",
                "1.31.3",
                "--set",
                "revision=canary"
            ]
        );
        assert_eq!(
            release_args("upgrade", "r", "c", "ns", "", "/v.yaml", &[]),
            ["upgrade", "r", "c", "-n", "ns", "-f", "/v.yaml"]
        );
    }

    #[test]
    fn splits_chart_and_version() {
        assert_eq!(
            split_chart("ingress-nginx-4.10.0"),
            ("ingress-nginx".into(), "4.10.0".into())
        );
        assert_eq!(split_chart("app-1.0.0-rc1"), ("app".into(), "1.0.0-rc1".into()));
        assert_eq!(split_chart("plain"), ("plain".into(), String::new()));
        assert_eq!(
            split_chart("cert-manager-v1.13.0"),
            ("cert-manager".into(), "v1.13.0".into())
        );
        assert_eq!(split_chart("my-2fa-1.0.0"), ("my-2fa".into(), "1.0.0".into()));
        assert_eq!(split_chart("legacy-1.2"), ("legacy".into(), "1.2".into()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn helm_four_retry_keeps_the_namespace_scope() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("helm");
        std::fs::write(
            &binary,
            r#"#!/bin/sh
echo "$*" >> "$0.log"
case " $* " in
    *" --all "*) echo "unknown flag: --all" >&2; exit 1 ;;
esac
printf '[{"name":"test","namespace":"%s"}]' "$3"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let helm = super::Helm {
            binary: binary.to_string_lossy().into(),
            entry: None,
        };
        let rows = helm
            .clone()
            .releases_in(["alpha".into(), "beta".into()].into())
            .await
            .unwrap();
        assert_eq!(
            rows.iter().map(|r| r.namespace.as_str()).collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
        let calls = || std::fs::read_to_string(binary.with_extension("log")).unwrap();
        assert!(!calls().contains("--all-namespaces"));
        helm.releases_in(Default::default()).await.unwrap();
        assert!(calls().contains("--all-namespaces"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn istio_release_commands_wait_for_resources_and_jobs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kaleido-helm-wait-{}", jiff::Timestamp::now().as_nanosecond()));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("helm");
        std::fs::write(&binary, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let helm = super::Helm {
            binary: binary.to_string_lossy().into(),
            entry: None,
        };
        let upgrade = helm
            .clone()
            .upgrade_wait(
                "mesh".into(),
                "istiod".into(),
                "istio/istiod".into(),
                "1.31.4".into(),
                String::new(),
                vec![],
            )
            .await
            .unwrap();
        let install = helm
            .install_with_wait(
                "istio/istiod".into(),
                "1.31.4".into(),
                "istiod-canary".into(),
                "mesh".into(),
                String::new(),
                vec!["revision=canary".into()],
            )
            .await
            .unwrap();
        for output in [upgrade, install] {
            assert!(output.lines().any(|s| s == "--wait"));
            assert!(output.lines().any(|s| s == "--wait-for-jobs"));
            assert!(output.contains("--timeout\n10m"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
