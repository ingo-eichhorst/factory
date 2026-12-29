//! Web analysis (#431): visits to the public sites, as totals a scope's own
//! tooling fetched from the collector (`examples/web-analysis`) and wrote to a
//! file. Factory only reads that file. Nothing visits the daemon: its HTTP
//! interface must stay off the internet, which is
//! why the collector runs elsewhere and is fetched from.
//!
//! Read fresh on every call, like every other view. A file that is missing,
//! too large, outside the instance or not the expected document is a reason on
//! that scope's row, never a failed request.
use chrono::{DateTime, NaiveDate, Utc};
use factory_kernel::{FactoryError, ScopeTree, WebTrafficDay, WebTrafficFact};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

/// Years of daily totals of a small site are a few MB.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// `scope.web_analysis`, as written. `file` is relative to the scope's own
/// directory. Checked on read, not at parse time: a bad path must not keep the
/// daemon from starting.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebAnalysisDecl {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// One scope's sites. `sites` is the document's own object, a site's name to
/// its `days`, `recent` visits and, while an older service is being replaced,
/// its `comparison`; the UI shapes it (`web-analysis-model.js`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebAnalysisScope {
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<DateTime<Utc>>,
    /// The IANA zone the document's days are cut in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// The collector's public address, for the tracking code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collector: Option<String>,
    #[serde(default)]
    pub sites: Map<String, Value>,
    /// Historical visits stay separate from the collector's own counts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub counterdev: BTreeMap<NaiveDate, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_error: Option<String>,
    /// Why there is nothing to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WebAnalysisReport {
    pub scopes: Vec<WebAnalysisScope>,
}

#[derive(Deserialize)]
struct Document {
    version: u64,
    generated_at: DateTime<Utc>,
    #[serde(default)]
    zone: Option<String>,
    #[serde(default)]
    collector: Option<String>,
    sites: Map<String, Value>,
}

pub struct Provider {
    pub root: std::path::PathBuf,
    pub scopes: ScopeTree,
    pub declarations: BTreeMap<String, WebAnalysisDecl>,
}

impl factory_kernel::FactProvider for Provider {
    type Level = factory_kernel::L1;
}

impl Provider {
    pub fn report(&self, scope: Option<&str>) -> factory_kernel::Result<WebAnalysisReport> {
        let (_, within) = self.scopes.subtree_scopes(scope)?;
        Ok(WebAnalysisReport {
            scopes: within
                .into_iter()
                .filter_map(|s| {
                    let decl = self.declarations.get(&s.name)?;
                    Some(read(&self.root, &s.name, &s.path, decl))
                })
                .collect(),
        })
    }
}

fn counts(data: &Value) -> Result<BTreeMap<NaiveDate, WebTrafficDay>, String> {
    let days = data["days"].as_object().ok_or("missing daily totals")?;
    days.iter()
        .map(|(day, fields)| {
            let date = day.parse().map_err(|_| format!("invalid date {day}"))?;
            let fields = fields
                .as_object()
                .ok_or_else(|| format!("invalid totals for {day}"))?;
            let count = |field: &str| match fields.get(field) {
                None => Ok(0), // The collector only writes nonzero counters.
                Some(v) => v["all"]
                    .as_u64()
                    .ok_or_else(|| format!("invalid {field} on {day}")),
            };
            Ok((
                date,
                WebTrafficDay {
                    visitors: count("visitors")?,
                    views: count("views")?,
                },
            ))
        })
        .collect()
}

#[async_trait::async_trait]
impl factory_kernel::Provide<WebTrafficFact> for Provider {
    type Query = Option<String>;
    type Value = Vec<WebTrafficFact>;
    type Error = FactoryError;

    async fn get(&self, scope: &Self::Query) -> factory_kernel::Result<Self::Value> {
        let mut facts = Vec::new();
        for row in self.report(scope.as_deref())?.scopes {
            if row.sites.is_empty() {
                facts.push(WebTrafficFact {
                    scope: row.scope,
                    site: String::new(),
                    generated_at: row.generated_at,
                    zone: row.zone,
                    days: BTreeMap::new(),
                    reason: row.reason.or_else(|| Some("no sites in the export".into())),
                });
                continue;
            }
            for (site, data) in row.sites {
                let (days, reason) = match counts(&data) {
                    Ok(days) => (days, None),
                    Err(reason) => (BTreeMap::new(), Some(reason)),
                };
                facts.push(WebTrafficFact {
                    scope: row.scope.clone(),
                    site,
                    generated_at: row.generated_at,
                    zone: row.zone.clone(),
                    days,
                    reason,
                });
            }
        }
        Ok(facts)
    }
}

/// One declaration's document. `scope_dir` is relative to the instance root.
pub fn read(root: &Path, scope: &str, scope_dir: &Path, decl: &WebAnalysisDecl) -> WebAnalysisScope {
    let mut row = WebAnalysisScope {
        scope: scope.to_string(),
        generated_at: None,
        zone: None,
        collector: None,
        sites: Map::new(),
        counterdev: BTreeMap::new(),
        history_error: None,
        reason: None,
    };
    match document(root, scope_dir, decl) {
        Ok(found) => {
            row.generated_at = Some(found.generated_at);
            row.zone = found.zone;
            row.collector = found.collector;
            row.sites = found.sites;
            if let Some(file) = decl.file.as_deref().and_then(|f| f.strip_suffix(".json")) {
                let archive = format!("{file}-counterdev.json");
                match history(root, scope_dir, &archive, row.sites.len()) {
                    Ok(days) => row.counterdev = days,
                    Err(reason) => row.history_error = Some(reason),
                }
            }
        }
        Err(reason) => row.reason = Some(reason),
    }
    row
}

fn history(
    root: &Path,
    scope_dir: &Path,
    file: &str,
    sites: usize,
) -> Result<BTreeMap<NaiveDate, u64>, String> {
    let path = root.join(scope_dir).join(file);
    if !path.try_exists().map_err(|e| format!("{file}: {e}"))? {
        return Ok(BTreeMap::new());
    }
    if sites != 1 {
        return Err(format!("{file}: the archive requires one site per export"));
    }
    #[derive(Deserialize)]
    struct Archive {
        visits: Year,
    }
    #[derive(Deserialize)]
    struct Year {
        year: Days,
    }
    #[derive(Deserialize)]
    struct Days {
        date: BTreeMap<NaiveDate, u64>,
    }
    let text = read_file(root, scope_dir, file)?;
    let archive: Archive = serde_json::from_str(&text)
        .map_err(|e| format!("{file}: invalid counter.dev history: {e}"))?;
    Ok(archive.visits.year.date)
}

fn read_file(root: &Path, scope_dir: &Path, file: &str) -> Result<String, String> {
    if Path::new(file).is_absolute() {
        return Err("the web_analysis file must be a path inside the scope".into());
    }
    let root = root.canonicalize().map_err(|e| format!("instance root: {e}"))?;
    let path = match root.join(scope_dir).join(file).canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("{file} does not exist yet: nothing has been fetched")),
        Err(e) => return Err(format!("{file}: {e}")),
    };
    // Resolved first, so neither `..` nor a symlink leads out of the instance.
    let inside = path.strip_prefix(&root).map_err(|_| format!("{file} is outside the instance"))?;
    if inside.components().any(|c| c.as_os_str().eq_ignore_ascii_case("secrets")) {
        return Err(format!("{file} is in a secrets directory"));
    }
    let handle = std::fs::File::open(&path).map_err(|e| format!("{file}: {e}"))?;
    if !handle.metadata().map_err(|e| format!("{file}: {e}"))?.is_file() {
        return Err(format!("{file} is not a regular file"));
    }
    let mut text = String::new();
    handle.take(MAX_BYTES + 1).read_to_string(&mut text).map_err(|e| format!("{file}: {e}"))?;
    if text.len() as u64 > MAX_BYTES {
        return Err(format!("{file} is larger than {MAX_BYTES} bytes"));
    }
    Ok(text)
}

fn document(root: &Path, scope_dir: &Path, decl: &WebAnalysisDecl) -> Result<Document, String> {
    let file = decl
        .file
        .as_deref()
        .filter(|f| !f.trim().is_empty())
        .ok_or("web_analysis names no file")?;
    let text = read_file(root, scope_dir, file)?;
    let found: Document = serde_json::from_str(&text).map_err(|e| format!("{file} is not a web analysis document: {e}"))?;
    if found.version != 1 {
        return Err(format!("{file} has version {}, this daemon reads version 1", found.version));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(file: &str) -> WebAnalysisDecl {
        WebAnalysisDecl { file: Some(file.into()) }
    }

    struct Dir(std::path::PathBuf);
    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("factory-web-analysis-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn instance(text: &str) -> Dir {
        let root = Dir::new();
        std::fs::create_dir_all(root.path().join("projects/site")).unwrap();
        std::fs::write(root.path().join("projects/site/web.json"), text).unwrap();
        root
    }

    const GOOD: &str = r#"{"version":1,"generated_at":"2026-12-26T10:00:00Z","zone":"Europe/Berlin",
        "sites":{"example.org":{"days":{"2026-12-26":{"visits":{"all":3}}},"recent":[]}}}"#;

    fn reason(root: &Path, file: &str) -> String {
        let row = read(root, "site", Path::new("projects/site"), &decl(file));
        assert!(row.sites.is_empty() && row.generated_at.is_none());
        row.reason.unwrap()
    }

    #[test]
    fn a_document_is_handed_over_as_written() {
        let root = instance(GOOD);
        let row = read(root.path(), "site", Path::new("projects/site"), &decl("web.json"));
        assert_eq!((row.reason.as_deref(), row.zone.as_deref()), (None, Some("Europe/Berlin")));
        assert_eq!(row.sites["example.org"]["days"]["2026-12-26"]["visits"]["all"], 3);
    }

    #[test]
    fn history_stays_separate_and_a_broken_archive_does_not_hide_the_live_counts() {
        let root = instance(GOOD);
        let path = root.path().join("projects/site/web-counterdev.json");
        let load = || {
            read(
                root.path(),
                "site",
                Path::new("projects/site"),
                &decl("web.json"),
            )
        };
        std::fs::write(
            &path,
            r#"{"visits":{"year":{"date":{"2026-12-01":5,"2026-12-26":6}}}}"#,
        )
        .unwrap();
        let row = load();
        assert_eq!(row.counterdev.values().copied().collect::<Vec<_>>(), [5, 6]);
        assert_eq!(
            row.sites["example.org"]["days"]["2026-12-26"]["visits"]["all"],
            3
        );
        std::fs::write(&path, r#"{"visits":{"year":{"date":{"2026-12-01":-1}}}}"#).unwrap();
        let row = load();
        assert!(row.history_error.is_some() && row.counterdev.is_empty());
        assert!(row.reason.is_none());
    }

    #[test]
    fn a_file_that_cannot_be_used_is_a_reason() {
        let root = instance(r#"{"version":2,"generated_at":"2026-12-26T10:00:00Z","sites":{}}"#);
        assert!(reason(root.path(), "web.json").contains("version 2"));
        assert!(reason(root.path(), "missing.json").contains("nothing has been fetched"));
        std::fs::write(root.path().join("projects/site/bad.json"), "[]").unwrap();
        assert!(reason(root.path(), "bad.json").contains("not a web analysis document"));
        assert!(reason(root.path(), "/etc/hosts").contains("inside the scope"));
        assert!(reason(root.path(), ".").contains("not a regular file"));
        let none = read(root.path(), "site", Path::new("projects/site"), &WebAnalysisDecl::default());
        assert_eq!(none.reason.as_deref(), Some("web_analysis names no file"));
    }

    #[test]
    fn nothing_outside_the_instance_or_in_secrets_is_read() {
        let outside = Dir::new();
        std::fs::write(outside.path().join("web.json"), GOOD).unwrap();
        let root = instance(GOOD);
        std::os::unix::fs::symlink(outside.path().join("web.json"), root.path().join("projects/site/link.json")).unwrap();
        assert!(reason(root.path(), "link.json").contains("outside the instance"));
        std::fs::create_dir_all(root.path().join("projects/site/Secrets")).unwrap();
        std::fs::write(root.path().join("projects/site/Secrets/web.json"), GOOD).unwrap();
        assert!(reason(root.path(), "Secrets/web.json").contains("secrets directory"));
    }
}
