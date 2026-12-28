//! The packages that lock files outside npm's and Rust's name: Python, Go, PHP, Ruby. A name is
//! asked about only where the file, or the tool's own settings, say it is a public one.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use super::Package;

static REQUIREMENTS: Lazy<Regex> = Lazy::new(|| Regex::new(r"^requirements[\w.-]*\.txt$").expect("compiles"));

pub(super) fn is_lock(name: &str) -> bool {
    matches!(name, "poetry.lock" | "uv.lock" | "go.mod" | "composer.lock" | "Gemfile.lock") || REQUIREMENTS.is_match(name)
}

/// What the tools' own settings on this Mac send elsewhere than to the public registries.
#[derive(Default)]
pub(super) struct Elsewhere {
    /// pip asks an index of the company's own.
    pub pip: bool,
    /// Go modules by the beginning of their name; `""`: all of them.
    pub go: Vec<String>,
}

pub(super) fn elsewhere(home: &Path) -> Elsewhere {
    let read = |f: &str| std::fs::read_to_string(home.join(f)).unwrap_or_default();
    let pip = [".pip/pip.conf", ".config/pip/pip.conf", "Library/Application Support/pip/pip.conf"].map(read).join("\n") + &std::fs::read_to_string("/etc/pip.conf").unwrap_or_default();
    let shell = [".zshenv", ".zprofile", ".zshrc", ".profile", ".bash_profile", ".bashrc", "Library/Application Support/go/env"].map(read).join("\n");
    let set = ["PIP_INDEX_URL", "PIP_EXTRA_INDEX_URL", "GOPRIVATE", "GONOSUMDB", "GONOPROXY", "GOPROXY"].iter().filter_map(|k| Some(format!("{k}={}\n", std::env::var(k).ok()?))).collect::<String>();
    told(&pip, &format!("{shell}\n{set}"))
}
fn told(pip: &str, set: &str) -> Elsewhere {
    let mut out = Elsewhere { pip: other_index(pip), go: vec![] };
    for (key, value) in set.lines().filter_map(|l| l.trim().trim_start_matches("export ").split_once('=')) {
        let value = value.trim().trim_matches(['"', '\'']);
        match key.trim() {
            "PIP_INDEX_URL" | "PIP_EXTRA_INDEX_URL" => out.pip |= !value.contains("//pypi.org"),
            "GOPRIVATE" | "GONOSUMDB" | "GONOPROXY" => out.go.extend(value.split(',').map(|p| p.trim().trim_start_matches("*.").split('*').next().unwrap_or_default().trim_end_matches('/').to_string())),
            "GOPROXY" if !value.contains("proxy.golang.org") => out.go.push(String::new()),
            _ => {}
        }
    }
    out
}
/// Whether pip's settings, or a requirements file, name an index that is not the public one.
fn other_index(text: &str) -> bool {
    static INDEX: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?m)^\s*(?:--)?(?:(?:extra-)?index-url|-i|find-links|-f)\s*[=\s]\s*(\S.*)$").expect("compiles"));
    INDEX.captures_iter(text).any(|c| !c[1].contains("//pypi.org"))
}

/// The public packages, the names left out, and whether something in it could not be told.
pub(super) fn packages(name: &str, text: &str, not: &Elsewhere) -> (Vec<Package>, BTreeSet<String>, bool) {
    let (mut out, mut left, mut unsure) = (vec![], BTreeSet::new(), false);
    let mut add = |ecosystem, name: &str, version: &str, public: bool| {
        if public && version.starts_with(|c: char| c.is_ascii_digit()) {
            out.push(Package { ecosystem, name: name.into(), version: version.into() });
        } else if !public {
            left.insert(name.to_string());
        }
    };
    // `A_b.c` and `a-b-c` are one
    let pypi = |n: &str| n.to_lowercase().replace(['_', '.'], "-");
    match name {
        "poetry.lock" | "uv.lock" => {
            let v: toml::Value = toml::from_str(text).unwrap_or(toml::Value::Boolean(false));
            for p in v.get("package").and_then(|p| p.as_array()).into_iter().flatten() {
                let get = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or_default();
                let from = p.get("source");
                // the project itself
                if from.is_some_and(|s| ["virtual", "editable", "directory"].iter().any(|k| s.get(k).is_some())) {
                    continue;
                }
                let public = from.is_none_or(|s| s.get("registry").and_then(|r| r.as_str()).is_some_and(|r| r.starts_with("https://pypi.org/")));
                add("PyPI", &pypi(get("name")), get("version"), public);
            }
        }
        "go.mod" => {
            static NEEDS: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:require\s+)?([\w.-]+\.[a-z]+(?:/[^\s]+)+)\s+v([0-9][^\s+]*)").expect("compiles"));
            // what is written here is the project's own, and its neighbours' may be private
            let own = text.lines().find_map(|l| l.trim().strip_prefix("module ")).map(|m| m.trim().splitn(3, '/').take(2).collect::<Vec<_>>().join("/")).filter(|m| m.contains('.'));
            for c in text.lines().filter(|l| !l.contains("=>")).filter_map(|l| NEEDS.captures(l.trim())) {
                let under = |p: &str| p.is_empty() || c[1] == *p || c[1].starts_with(&format!("{p}/")) || c[1].split('/').next().is_some_and(|host| host.ends_with(&format!(".{p}")));
                add("Go", &c[1], &c[2], !not.go.iter().chain(&own).any(|p| under(p)));
            }
        }
        "composer.lock" => {
            let v: Value = serde_json::from_str(text).unwrap_or_default();
            for p in ["packages", "packages-dev"].iter().flat_map(|k| v[*k].as_array().into_iter().flatten()) {
                add("Packagist", p["name"].as_str().unwrap_or_default(), p["version"].as_str().unwrap_or_default().trim_start_matches('v'), p["notification-url"] == "https://packagist.org/downloads/");
            }
        }
        "Gemfile.lock" => {
            static GEM: Lazy<Regex> = Lazy::new(|| Regex::new(r"^    ([\w.-]+) \(([0-9][\w.]*)").expect("compiles"));
            for part in text.split("\n\n").filter(|p| !p.trim_start().starts_with("PATH")) {
                let mut from = part.lines().filter_map(|l| l.strip_prefix("  remote: ")).peekable();
                let public = part.trim_start().starts_with("GEM") && from.peek().is_some() && from.all(|r| r.trim() == "https://rubygems.org/");
                part.lines().filter_map(|l| GEM.captures(l)).for_each(|c| add("RubyGems", &c[1], &c[2], public));
            }
        }
        _ => {
            static PINNED: Lazy<Regex> = Lazy::new(|| Regex::new(r"^([A-Za-z0-9][\w.-]*)\s*(?:\[[^\]]*\])?\s*(?:===?\s*([0-9][^\s;,\\]*))?").expect("compiles"));
            let public = !not.pip && !other_index(text);
            for c in text.lines().filter_map(|l| PINNED.captures(l.trim())) {
                match c.get(2) {
                    Some(v) => add("PyPI", &pypi(&c[1]), v.as_str(), public),
                    None => unsure = true,
                }
            }
        }
    }
    (out, left, unsure)
}

/// The lock file's name, and where it is.
pub(super) type Lock = (String, PathBuf);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_known_to_be_public_is_asked_about() {
        let none = Elsewhere::default();
        let of = |name: &str, text: &str, not: &Elsewhere| {
            let (a, l, unsure) = packages(name, text, not);
            (a.into_iter().map(|p| format!("{} {}@{}", p.ecosystem, p.name, p.version)).collect::<Vec<_>>().join(" "), l.into_iter().collect::<Vec<_>>().join(" "), unsure)
        };
        let is = |a: &str, l: &str, u| (a.to_string(), l.to_string(), u);
        let poetry = "[[package]]\nname = \"Jinja2\"\nversion = \"2.10\"\n[[package]]\nname = \"plan\"\nversion = \"1.0\"\n[package.source]\ntype = \"legacy\"\nurl = \"https://pypi.acme.test\"\n";
        assert_eq!(of("poetry.lock", poetry, &none), is("PyPI jinja2@2.10", "plan", false));
        let uv = "[[package]]\nname = \"app\"\nversion = \"1.0\"\nsource = { virtual = \".\" }\n[[package]]\nname = \"a_b\"\nversion = \"2.0\"\nsource = { registry = \"https://pypi.org/simple\" }\n[[package]]\nname = \"plan\"\nversion = \"1.0\"\nsource = { registry = \"https://pypi.acme.test\" }\n";
        assert_eq!(of("uv.lock", uv, &none), is("PyPI a-b@2.0", "plan", false));
        assert_eq!(of("requirements.txt", "# x\nflask==1.0 ; python_version > '3'\nrequests[socks]==2.19.1\n", &none), is("PyPI flask@1.0 PyPI requests@2.19.1", "", false));
        assert!(of("requirements.txt", "flask>=1.0\n", &none).2, "without a version it cannot be asked about");
        assert_eq!(of("requirements-dev.txt", "--extra-index-url https://pypi.acme.test\nplan==1.0\n", &none).1, "plan");
        let go = "module github.com/acme/shop\nrequire golang.org/x/text v0.3.0\nrequire (\n\tgithub.com/gin-gonic/gin v1.6.0 // indirect\n\tgithub.com/acme/plan v1.0.0\n\tgit.corp.test/x/y v1.0.0\n)\nreplace a.test/x/z => ../z\n";
        let not = told("[global]\nindex-url = https://pypi.acme.test/simple\n", "export GOPRIVATE=\"*.corp.test\"\n");
        assert_eq!(of("go.mod", go, &not), is("Go golang.org/x/text@0.3.0 Go github.com/gin-gonic/gin@1.6.0", "git.corp.test/x/y github.com/acme/plan", false));
        assert_eq!(of("go.mod", go, &told("", "GOPROXY=https://go.acme.test")).0, "");
        assert_eq!(of("requirements.txt", "flask==1.0\n", &not).1, "flask");
        let composer = r#"{"packages":[{"name":"a/b","version":"v1.2.0","notification-url":"https://packagist.org/downloads/"},{"name":"acme/plan","version":"1.0.0"}]}"#;
        assert_eq!(of("composer.lock", composer, &none), is("Packagist a/b@1.2.0", "acme/plan", false));
        let gems = "GEM\n  remote: https://rubygems.org/\n  specs:\n    rack (2.0.1)\n      x (~> 1)\n\nGEM\n  remote: https://gems.acme.test/\n  specs:\n    plan (1.0)\n\nDEPENDENCIES\n  rack\n";
        assert_eq!(of("Gemfile.lock", gems, &none), is("RubyGems rack@2.0.1", "plan", false));
    }
}
