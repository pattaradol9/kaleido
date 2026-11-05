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
        // Helm 3 needs `--all` to include failed and pending releases; Helm 4 lists every status
        // by default and rejects the flag.
        let text = match self
            .run(&["list", "--all-namespaces", "--all", "--output", "json"])
            .await
        {
            Err(err) if err.to_string().contains("unknown flag: --all") => {
                self.run(&["list", "--all-namespaces", "--output", "json"]).await?
            }
            other => other?,
        };
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn history(self, namespace: String, name: String) -> Result<Vec<Revision>> {
        let text = self
            .run(&["history", &name, "-n", &namespace, "--output", "json"])
            .await?;
        let mut revisions: Vec<Revision> = serde_json::from_str(&text)?;
        revisions.reverse();
        Ok(revisions)
    }

    pub async fn values(self, namespace: String, name: String, all: bool) -> Result<String> {
        let mut args = vec![
            "get",
            "values",
            name.as_str(),
            "-n",
            namespace.as_str(),
            "--output",
            "yaml",
        ];
        if all {
            args.push("--all");
        }
        self.run(&args).await
    }

    pub async fn manifest(self, namespace: String, name: String) -> Result<String> {
        self.run(&["get", "manifest", &name, "-n", &namespace]).await
    }

    pub async fn notes(self, namespace: String, name: String) -> Result<String> {
        self.run(&["get", "notes", &name, "-n", &namespace]).await
    }

    pub async fn rollback(self, namespace: String, name: String, revision: i64) -> Result<String> {
        self.run(&["rollback", &name, &revision.to_string(), "-n", &namespace])
            .await
    }

    pub async fn uninstall(self, namespace: String, name: String) -> Result<String> {
        self.run(&["uninstall", &name, "-n", &namespace]).await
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
        self.release_op("upgrade", namespace, name, chart, version, values, set)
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
        self.release_op("install", namespace, name, chart, version, values, set)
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
    ) -> Result<String> {
        let file = write_values(&values)?;
        let path = file.to_string_lossy().into_owned();
        let args = release_args(verb, &name, &chart, &namespace, &version, &path, &set);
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
        self.run(&["repo", "add", &name, &url]).await?;
        self.run(&["repo", "update", &name]).await
    }

    pub async fn remove_repo(self, name: String) -> Result<String> {
        self.run(&["repo", "remove", &name]).await
    }

    pub async fn search(self, query: String) -> Result<Vec<Chart>> {
        let mut args = vec!["search", "repo"];
        if !query.is_empty() {
            args.push(&query);
        }
        args.extend(["--output", "json"]);
        let text = self.run(&args).await?;
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn chart_versions(self, chart: String) -> Result<Vec<Chart>> {
        let text = self
            .run(&["search", "repo", &chart, "--versions", "--output", "json"])
            .await?;
        let charts: Vec<Chart> = serde_json::from_str(&text)?;
        Ok(charts.into_iter().filter(|c| c.name == chart).collect())
    }

    pub async fn chart_readme(self, chart: String, version: String) -> Result<String> {
        let mut args = vec!["show", "readme", chart.as_str()];
        if !version.is_empty() {
            args.extend(["--version", version.as_str()]);
        }
        self.run(&args).await
    }

    pub async fn chart_values(self, chart: String, version: String) -> Result<String> {
        let mut args = vec!["show", "values", chart.as_str()];
        if !version.is_empty() {
            args.extend(["--version", version.as_str()]);
        }
        self.run(&args).await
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
    // The version is the first `-`-separated suffix that looks like `1.2...`, so pre-release
    // versions such as `app-1.0.0-rc1` keep their tail.
    let split = chart.match_indices('-').map(|(i, _)| i).find(|&i| {
        let rest = &chart[i + 1..];
        rest.starts_with(|c: char| c.is_ascii_digit()) && rest.contains('.')
    });
    match split {
        Some(i) => (chart[..i].to_string(), chart[i + 1..].to_string()),
        None => (chart.to_string(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::{release_args, split_chart};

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
    }
}
