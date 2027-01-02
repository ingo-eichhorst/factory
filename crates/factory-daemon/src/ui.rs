//! The web UI, compiled into the daemon so there is still one artefact to run.
//!
//! The page is split into ES modules -- one per view -- rather than one long
//! file. The browser resolves the imports itself, so there is no build step and
//! no bundler; the cost is that every file has to be named here to be served.
//! The list is short and a missing entry fails loudly in the browser console,
//! which is the trade worth making at this size.

pub const INDEX_HTML: &str = include_str!("../../../ui/index.html");

/// What `/` answers to whoever has not logged in.
const LOGIN_HTML: &str = include_str!("../../../ui/login.html");

/// The files of the login page, and with it all the UI serves without a login.
pub const LOGIN_ASSETS: [&str; 4] = ["app.css", "js/theme-boot.js", "js/login.js", "js/login-form.js"];

/// The login page, or, while there is no password to log in with, the same
/// page saying how to set one.
pub fn login_page(password_set: bool) -> std::borrow::Cow<'static, str> {
    match password_set {
        true => LOGIN_HTML.into(),
        false => LOGIN_HTML.replace(r#"data-login="ask""#, r#"data-login="unset""#).into(),
    }
}

/// Everything the page asks for after the first byte, by request path.
const ASSETS: &[(&str, &str, &str)] = &[
    // `#343`: the head's theme script, a file of its own so the UI's CSP
    // needs no `'unsafe-inline'` for scripts; the Pages view and its model.
    ("js/theme-boot.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/theme-boot.js")),
    ("js/pages.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/pages.js")),
    ("js/pages-model.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/pages-model.js")),
    ("js/login.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/login.js")),
    ("js/login-form.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/login-form.js")),
    (
        "js/budget.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/budget.js"),
    ),
    (
        "js/budget-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/budget-model.js"),
    ),
    (
        "app.css",
        "text/css; charset=utf-8",
        include_str!("../../../ui/app.css"),
    ),
    // `#403`: the helpers every view shares, and their pure half.
    ("js/ui.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/ui.js")),
    ("js/ui-model.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/ui-model.js")),
    (
        "js/core.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/core.js"),
    ),
    (
        "js/detail.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/detail.js"),
    ),
    (
        "js/modal.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/modal.js"),
    ),
    (
        "js/terminal.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/terminal.js"),
    ),
    ("js/chat.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/chat.js")),
    ("js/chat-model.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/chat-model.js")),
    (
        "js/tasks.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/tasks.js"),
    ),
    (
        "js/task-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/task-model.js"),
    ),
    (
        "js/usage-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/usage-model.js"),
    ),
    (
        "js/estimate-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/estimate-model.js"),
    ),
    (
        "js/pending-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/pending-model.js"),
    ),
    (
        "js/workflows.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/workflows.js"),
    ),
    (
        "js/workflow-graph.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/workflow-graph.js"),
    ),
    (
        "js/workflow-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/workflow-model.js"),
    ),
    (
        "js/task-form.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/task-form.js"),
    ),
    (
        "js/schedule.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/schedule.js"),
    ),
    ("js/refresh.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/refresh.js")),
    (
        "js/agents.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/agents.js"),
    ),
    (
        "js/agent-config.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/agent-config.js"),
    ),
    (
        "js/agents-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/agents-model.js"),
    ),
    (
        "js/occupancy.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/occupancy.js"),
    ),
    (
        "js/occupancy-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/occupancy-model.js"),
    ),
    (
        "js/agent-runtime.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/agent-runtime.js"),
    ),
    (
        "js/roles.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/roles.js"),
    ),
    (
        "js/sandboxes.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/sandboxes.js"),
    ),
    (
        "js/secrets.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/secrets.js"),
    ),
    (
        "js/secrets-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/secrets-model.js"),
    ),
    (
        "js/dependencies-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/dependencies-model.js"),
    ),
    (
        "js/service-observations-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/service-observations-model.js"),
    ),
    (
        "js/dependency-finding.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/dependency-finding.js"),
    ),
    (
        "js/dependencies.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/dependencies.js"),
    ),
    (
        "js/observation-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/observation-model.js"),
    ),
    (
        "js/accounts-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/accounts-model.js"),
    ),
    (
        "js/agent-access-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/agent-access-model.js"),
    ),
    (
        "js/observation.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/observation.js"),
    ),
    (
        "js/doctor-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/doctor-model.js"),
    ),
    (
        "js/doctor.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/doctor.js"),
    ),
    ("js/dates.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/dates.js")),
    ("js/dates-model.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/dates-model.js")),
    ("js/skills-model.js", "text/javascript; charset=utf-8", include_str!("../../../ui/js/skills-model.js")),
    (
        "js/benchmarks.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/benchmarks.js"),
    ),
    (
        "js/bench-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/bench-model.js"),
    ),
    (
        "js/datasets.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/datasets.js"),
    ),
    (
        "js/bench-runs.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/bench-runs.js"),
    ),
    (
        "js/knowledge.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/knowledge.js"),
    ),
    (
        "js/knowledge-graph.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/knowledge-graph.js"),
    ),
    (
        "js/scopes.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/scopes.js"),
    ),
    (
        "js/clock-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/clock-model.js"),
    ),
    (
        "js/policy-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/policy-model.js"),
    ),
    (
        "js/policy.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/policy.js"),
    ),
    (
        "js/goals-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/goals-model.js"),
    ),
    (
        "js/goals.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/goals.js"),
    ),
    (
        "js/quality-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/quality-model.js"),
    ),
    (
        "js/quality.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/quality.js"),
    ),
    (
        "js/suggestions-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/suggestions-model.js"),
    ),
    (
        "js/suggestions.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/suggestions.js"),
    ),
    (
        "js/metrics-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/metrics-model.js"),
    ),
    (
        "js/metrics.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/metrics.js"),
    ),
    (
        "js/scenarios-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/scenarios-model.js"),
    ),
    (
        "js/operations.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/operations.js"),
    ),
    (
        "js/choice-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/choice-model.js"),
    ),
    (
        "js/operations-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/operations-model.js"),
    ),
    (
        "js/intake.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/intake.js"),
    ),
    (
        "js/intake-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/intake-model.js"),
    ),
    (
        "js/scenarios.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/scenarios.js"),
    ),
    (
        "js/dashboard.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/dashboard.js"),
    ),
    (
        "js/dashboard-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/dashboard-model.js"),
    ),
    (
        "js/signposts-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/signposts-model.js"),
    ),
    (
        "js/dashboard-tiles-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/dashboard-tiles-model.js"),
    ),
    (
        "js/dashboard-editor-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/dashboard-editor-model.js"),
    ),
    (
        "js/activity.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/activity.js"),
    ),
    (
        "js/site.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/site.js"),
    ),
    (
        "js/site-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/site-model.js"),
    ),
    (
        "js/site-kinds.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/site-kinds.js"),
    ),
    (
        "js/site-work.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/site-work.js"),
    ),
    (
        "js/site-inside.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/site-inside.js"),
    ),
    (
        "js/site-panel.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/site-panel.js"),
    ),
    (
        "js/site-scene.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/site-scene.js"),
    ),
    (
        "js/infrastructure.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/infrastructure.js"),
    ),
    (
        "js/infra-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/infra-model.js"),
    ),
    (
        "js/backup.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/backup.js"),
    ),
    (
        "js/backup-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/backup-model.js"),
    ),
    (
        "js/mac.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/mac.js"),
    ),
    (
        "js/mac-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/mac-model.js"),
    ),
    (
        "js/environments.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/environments.js"),
    ),
    (
        "js/web-analysis.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/web-analysis.js"),
    ),
    (
        "js/web-analysis-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/web-analysis-model.js"),
    ),
    (
        "js/notifications.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/notifications.js"),
    ),
    (
        "js/notifications-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/notifications-model.js"),
    ),
    (
        "js/funnel.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/funnel.js"),
    ),
    (
        "js/funnel-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/funnel-model.js"),
    ),
    (
        "js/environments-model.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/environments-model.js"),
    ),
    (
        "js/app.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/js/app.js"),
    ),
    // Vendored rather than fetched from a CDN: the daemon compiles this in, so
    // a machine with no internet still has the render mode available. r128,
    // unmodified, from https://cdnjs.cloudflare.com/ajax/libs/three.js/r128/three.min.js
    (
        "vendor/three.min.js",
        "text/javascript; charset=utf-8",
        include_str!("../../../ui/vendor/three.min.js"),
    ),
];

/// The content type and body for one asset path, or `None` -- which the route
/// turns into a 404 rather than guessing.
pub fn asset(path: &str) -> Option<(&'static str, &'static str)> {
    ASSETS
        .iter()
        .find(|(name, _, _)| *name == path)
        .map(|(_, mime, body)| (*mime, *body))
}

#[cfg(test)]
mod tests {
    /// Every module the page imports has to be in the table, or the browser
    /// gets a 404 for a file that exists on disk. Catch that here rather than
    /// in someone's console.
    #[test]
    fn every_module_on_disk_is_served() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/js");
        for entry in std::fs::read_dir(dir).expect("ui/js") {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            if !name.ends_with(".js") {
                continue;
            }
            assert!(
                super::asset(&format!("js/{name}")).is_some(),
                "ui/js/{name} is not in the served list"
            );
        }
    }

    /// The same, for the vendored libraries: a daemon with no internet still
    /// has to find them under `/ui/vendor/`.
    #[test]
    fn every_vendored_file_on_disk_is_served() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/vendor");
        for entry in std::fs::read_dir(dir).expect("ui/vendor") {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            assert!(
                super::asset(&format!("vendor/{name}")).is_some(),
                "ui/vendor/{name} is not in the served list"
            );
        }
    }

    /// The login page is served to anyone, so what it names has to be open,
    /// and what is open has to exist.
    #[test]
    fn the_login_page_asks_for_nothing_but_its_own_files() {
        let page = super::login_page(true);
        for (at, _) in page.match_indices("/ui/") {
            let file: String = page[at + 4..].chars().take_while(|c| *c != '"').collect();
            assert!(super::LOGIN_ASSETS.contains(&file.as_str()), "{file} is behind the login");
        }
        for file in super::LOGIN_ASSETS {
            let (_, body) = super::asset(file).unwrap_or_else(|| panic!("{file} is not served"));
            for (at, _) in body.match_indices(" from \"./") {
                let module: String = body[at + 9..].chars().take_while(|c| *c != '"').collect();
                assert!(super::LOGIN_ASSETS.contains(&format!("js/{module}").as_str()), "{file} imports {module}");
            }
        }
        assert!(super::login_page(false).contains(r#"data-login="unset""#));
        assert!(super::login_page(false).contains("factory login set-password"));
    }

    #[test]
    fn dashboard_menu_owns_the_requested_views_in_order() {
        let dashboard = super::INDEX_HTML
            .find("id=\"lv-dash\"")
            .expect("Dashboard primary menu");
        let l6 = super::INDEX_HTML.find("id=\"lv-dir\"").expect("L6 menu");
        assert!(dashboard < l6, "Dashboard should be a peer before L6-L1");

        let tabs = ["tab-dashboard", "tab-site", "tab-activity", "tab-inbox"];
        let positions: Vec<_> = tabs
            .iter()
            .map(|id| super::INDEX_HTML.find(&format!("id=\"{id}\"")).expect(id))
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(super::INDEX_HTML.contains("id=\"view-inbox\""));
    }
}
