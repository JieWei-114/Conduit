//! What the files that build and run a service leave open: Dockerfiles, Docker Compose,
//! Kubernetes, GitHub Actions, Terraform. Read as they are written: what a template or an overlay adds
//! later is not known here.

use base64::Engine;
use once_cell::sync::Lazy;
use regex::Regex;
use yaml_rust2::Yaml;

use super::{finding, in_tests, looks_real, mark_of, Check, Finding, Level, Level::{High, Low, Medium}};

/// Ports of databases, caches and brokers: nothing a stranger should reach.
const STORES: [(u16, &str); 12] = [(5432, "PostgreSQL"), (3306, "MySQL"), (27017, "MongoDB"), (6379, "Redis"), (9200, "Elasticsearch"), (9042, "Cassandra"), (8123, "ClickHouse"), (6650, "Pulsar"), (9092, "Kafka"), (5672, "RabbitMQ"), (11211, "Memcached"), (2379, "etcd")];

/// Which check reads this file, and what it found; no findings at all: it could not be read.
pub(super) fn setup(path: &str, text: &str) -> Option<(Check, Option<Vec<Finding>>)> {
    static COMPOSE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(docker-)?compose[\w.-]*\.ya?ml$").expect("compiles"));
    let base = path.rsplit('/').next().unwrap_or(path);
    if in_tests(path) {
        return None;
    }
    if base.starts_with("Dockerfile") || base.starts_with("Containerfile") || base.to_lowercase().ends_with(".dockerfile") {
        return Some((Check::Docker, Some(dockerfile(path, text))));
    }
    if base.ends_with(".tf") {
        return Some((Check::Terraform, Some(terraform(path, text))));
    }
    if !(base.ends_with(".yml") || base.ends_with(".yaml")) {
        return None;
    }
    let read = |f: fn(&str, &str, &[Yaml]) -> Vec<Finding>| crate::server::observe::config::yaml(text, "YAML").map(|docs| f(path, text, &docs)).ok();
    if path.contains(".github/workflows/") {
        Some((Check::Actions, read(workflow)))
    } else if COMPOSE.is_match(base) {
        Some((Check::Compose, read(compose)))
    } else if text.contains("apiVersion:") && text.contains("kind:") {
        Some((Check::Kubernetes, read(kubernetes)))
    } else {
        None
    }
}

/// The first line that begins so, and what it says.
fn line_of(text: &str, begins: &str) -> (usize, String) {
    text.lines().enumerate().find(|(_, l)| l.trim().trim_start_matches("- ").starts_with(begins)).map_or((1, String::new()), |(i, l)| (i + 1, l.trim().into()))
}
fn at(f: Finding, line: impl AsRef<str>) -> Finding {
    Finding { line: mark_of(line.as_ref()), ..f }
}
fn items(y: &Yaml) -> &[Yaml] {
    y.as_vec().map_or(&[], Vec::as_slice)
}
fn pairs(y: &Yaml) -> impl Iterator<Item = (&str, &Yaml)> {
    y.as_hash().into_iter().flatten().filter_map(|(k, v)| Some((k.as_str()?, v)))
}
/// A value as it is written, whatever YAML takes it for.
fn said(y: &Yaml) -> String {
    match y {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

// ---------- Dockerfile ----------

fn dockerfile(path: &str, text: &str) -> Vec<Finding> {
    static PIPED: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(?:curl|wget)\b[^|&;]*\|\s*(?:sudo\s+)?(?:ba|z|da)?sh\b").expect("compiles"));
    // each instruction on one line, with the line it begins at
    let (mut steps, mut open): (Vec<(usize, String)>, bool) = (vec![], false);
    for (i, l) in text.lines().enumerate() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let part = l.trim_end_matches('\\').trim_end();
        match steps.last_mut().filter(|_| open) {
            Some(last) => last.1.push_str(&format!(" {part}")),
            None => steps.push((i + 1, part.to_string())),
        }
        open = l.ends_with('\\');
    }
    let mut out = vec![];
    // the stages by name, each with whether it runs as somebody else than root
    let mut stages: Vec<(String, bool)> = vec![];
    let mut user_line = 1;
    for (n, step) in &steps {
        let mut words = step.split_whitespace();
        let (what, rest) = (words.next().unwrap_or_default().to_uppercase(), words.filter(|w| !w.starts_with("--")).collect::<Vec<_>>());
        match (what.as_str(), rest.first()) {
            ("FROM", Some(image)) => {
                let from = stages.iter().find(|(name, _)| !name.is_empty() && name.eq_ignore_ascii_case(image)).map(|(_, safe)| *safe);
                let tag = image.rsplit('/').next().and_then(|i| i.split_once(':')).map(|(_, t)| t);
                if from.is_none() && *image != "scratch" && !image.contains(['$', '@']) && matches!(tag, None | Some("latest")) {
                    out.push(at(finding(Low, Check::Docker, "The base image has no fixed version", format!("{path}:{n}"), format!("{image} names no version: the next build may bring in something nobody looked at."), "Name a version, best with its digest (`image:1.2.3@sha256:…`), and let Dependabot raise it."), step));
                }
                let safe = from.unwrap_or_else(|| ["nonroot", "unprivileged", "rootless"].iter().any(|w| image.contains(w)));
                stages.push((rest.iter().position(|w| w.eq_ignore_ascii_case("as")).and_then(|i| rest.get(i + 1)).map(|s| s.to_string()).unwrap_or_default(), safe));
                user_line = *n;
            }
            ("USER", Some(user)) => {
                if let Some(s) = stages.last_mut() {
                    s.1 = !matches!(user.split(':').next(), Some("root" | "0"));
                }
                user_line = *n;
            }
            ("RUN", _) if PIPED.is_match(step) => out.push(at(finding(Low, Check::Docker, "A remote script is run without a checksum", format!("{path}:{n}"), "Whoever controls that site, or the way to it, decides what is in the image.", "Fetch a fixed version, compare its checksum, then run it; or install it from the system's packages."), step)),
            _ => {}
        }
    }
    if stages.last().is_some_and(|(_, safe)| !safe) {
        out.push(finding(Low, Check::Docker, "The container runs as root", format!("{path}:{user_line}"), "Someone who gets in through the program is root in the container: one more hole and they are on the machine.", "Make a user in the last stage and switch to it: `USER 10001`."));
    }
    out
}

// ---------- Docker Compose ----------

fn compose(path: &str, text: &str, docs: &[Yaml]) -> Vec<Finding> {
    let mut out = vec![];
    for (name, s) in docs.iter().flat_map(|d| pairs(&d["services"])) {
        let (n, _) = line_of(text, &format!("{name}:"));
        let place = format!("{path}:{n}");
        if s["privileged"].as_bool() == Some(true) {
            out.push(at(finding(High, Check::Compose, format!("{name} is privileged"), &place, "`privileged` takes the walls of the container away: whoever is in it has the machine.", "Take it out, and give the one thing it needs with `cap_add` or `devices`."), "privileged"));
        }
        if items(&s["volumes"]).iter().any(|v| said(v).starts_with("/var/run/docker.sock") || said(&v["source"]) == "/var/run/docker.sock") {
            out.push(at(finding(Medium, Check::Compose, format!("{name} has access to the Docker socket"), &place, "With Docker's socket it can start a container that has the whole machine, read-only or not.", "Take it out if it can do without; else put a proxy between that lets only the calls it needs through."), "docker.sock"));
        }
        let open: Vec<&str> = items(&s["ports"]).iter().filter_map(published).filter_map(|port| STORES.iter().find(|(n, _)| *n == port)).map(|(_, what)| *what).collect();
        if let Some(what) = open.first() {
            out.push(at(finding(Medium, Check::Compose, format!("{name} can be reached from the network"), &place, format!("Its port ({what}) is published on every address of the machine, past its firewall on Linux: anyone on the same network can try it."), "Put the machine's own address before the port: `127.0.0.1:5432:5432`. Other containers reach it by its name without any."), "ports"));
        }
    }
    out
}

/// The container's port, if it is published to more than this machine.
fn published(p: &Yaml) -> Option<u16> {
    if p.as_hash().is_some() {
        let own = said(&p["host_ip"]);
        return if own.contains("127.0.0.1") || own.contains("localhost") || own.contains("::1") { None } else { said(&p["target"]).parse().ok() };
    }
    let p = said(p);
    if p.contains("127.0.0.1") || p.contains("localhost") || p.contains("[::1]") {
        return None;
    }
    // alone, it gets a port nobody knows beforehand; that is open all the same
    p.rsplit(':').next()?.split('/').next()?.parse().ok()
}

// ---------- Kubernetes ----------

fn kubernetes(path: &str, text: &str, docs: &[Yaml]) -> Vec<Finding> {
    let mut out = vec![];
    for d in docs {
        let (kind, name) = (said(&d["kind"]), said(&d["metadata"]["name"]));
        let place = format!("{path}:{}", line_of(text, &format!("name: {name}")).0);
        let pod = match kind.as_str() {
            "Pod" => &d["spec"],
            "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Job" => &d["spec"]["template"]["spec"],
            "CronJob" => &d["spec"]["jobTemplate"]["spec"]["template"]["spec"],
            "Role" | "ClusterRole" => {
                let all = |y: &Yaml| items(y).iter().any(|v| said(v) == "*");
                if items(&d["rules"]).iter().any(|r| all(&r["verbs"]) && all(&r["resources"])) {
                    out.push(at(finding(Medium, Check::Kubernetes, format!("{kind} {name} allows everything"), &place, "Whoever takes over what uses it can read every secret there and run anything.", "Name the resources and the verbs it needs."), "rules"));
                }
                continue;
            }
            "Secret" => {
                let real = |v: &Yaml| base64::engine::general_purpose::STANDARD.decode(said(v).trim()).ok().and_then(|b| String::from_utf8(b).ok()).is_some_and(|v| looks_real(&v));
                if pairs(&d["data"]).any(|(_, v)| real(v)) {
                    out.push(at(finding(High, Check::Kubernetes, format!("Secret {name} is written in the code"), &place, "base64 hides nothing: everyone who can read the code can read it.", "Change what it holds where it is used, then keep it in a vault (External Secrets) or encrypted (SOPS, Sealed Secrets)."), "data"));
                }
                continue;
            }
            _ => continue,
        };
        for word in ["hostNetwork", "hostPID", "hostIPC"].into_iter().filter(|w| pod[*w].as_bool() == Some(true)) {
            out.push(at(finding(Medium, Check::Kubernetes, format!("{name} shares the node's own ({word})"), &place, "It sees what the node and the other pods on it do.", format!("Take `{word}` out unless it is a tool of the cluster itself.")), word));
        }
        if items(&pod["volumes"]).iter().any(|v| said(&v["hostPath"]["path"]).ends_with(".sock")) {
            out.push(at(finding(Medium, Check::Kubernetes, format!("{name} has access to the container runtime socket"), &place, "Through its socket it can start a container that has the whole node.", "Take the mount out, or use the cluster's API with a narrow role."), "hostPath"));
        }
        let own = &pod["securityContext"];
        let mut root = vec![];
        for c in items(&pod["containers"]).iter().chain(items(&pod["initContainers"])) {
            let (called, s) = (said(&c["name"]), &c["securityContext"]);
            if s["privileged"].as_bool() == Some(true) {
                out.push(at(finding(High, Check::Kubernetes, format!("{name} is privileged"), &place, format!("`privileged` on {called} takes the walls of the container away."), "Take it out, and add the one capability it needs."), "privileged"));
            }
            // one without an image is a patch: the rest of it is written elsewhere
            let not_root = [s, own].iter().find_map(|x| x["runAsNonRoot"].as_bool()) == Some(true) || [s, own].iter().find_map(|x| x["runAsUser"].as_i64()).is_some_and(|u| u > 0);
            if !c["image"].is_badvalue() && !(not_root && s["allowPrivilegeEscalation"].as_bool() == Some(false)) {
                root.push(called);
            }
        }
        if !root.is_empty() {
            out.push(at(finding(Low, Check::Kubernetes, format!("{name} may run as root, or become it"), &place, format!("Nothing here forbids it for {}. An overlay may: this file does not say.", root.join(", ")), "Set `runAsNonRoot: true` and, on each container, `allowPrivilegeEscalation: false`."), "securityContext"));
        }
    }
    out
}

// ---------- GitHub Actions ----------

fn workflow(path: &str, text: &str, docs: &[Yaml]) -> Vec<Finding> {
    // texts anyone who opens an issue or a pull request writes
    static STRANGERS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\$\{\{[^}]*\bgithub\.(?:head_ref|event\.(?:[\w.*\[\]]*\.)?(?:title|body|message|ref|label|page_name|default_branch|email|name))\b[^}]*\}\}").expect("compiles"));
    let Some(d) = docs.first() else { return vec![] };
    let on = &d["on"];
    let by_stranger = on.as_str() == Some("pull_request_target") || items(on).iter().any(|v| v.as_str() == Some("pull_request_target")) || pairs(on).any(|(k, _)| k == "pull_request_target");
    let mut out = vec![];
    let (mut unpinned, mut unsaid) = (vec![], d["permissions"].is_badvalue());
    let all_may = |y: &Yaml| y.as_str() == Some("write-all");
    let mut wide = all_may(&d["permissions"]);
    let mut no_job_says = false;
    for (job, j) in pairs(&d["jobs"]) {
        wide |= all_may(&j["permissions"]);
        no_job_says |= j["permissions"].is_badvalue();
        let called = j["uses"].as_str();
        for uses in called.into_iter().chain(items(&j["steps"]).iter().filter_map(|s| s["uses"].as_str())) {
            let fixed = uses.rsplit_once('@').is_some_and(|(_, v)| v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit()));
            if !fixed && !["./", "docker://", "actions/", "github/"].iter().any(|p| uses.starts_with(p)) && !unpinned.contains(&uses) {
                unpinned.push(uses);
            }
        }
        for s in items(&j["steps"]) {
            // `run`, and the scripts given to actions/github-script
            for script in [&s["run"], &s["with"]["script"]].into_iter().filter_map(Yaml::as_str) {
                if let Some(m) = STRANGERS.find(script) {
                    let line = text.lines().position(|l| l.contains(m.as_str())).map_or(1, |i| i + 1);
                    out.push(at(finding(High, Check::Actions, format!("Script injection in {job}"), format!("{path}:{line}"), format!("{} is put into the script before the shell reads it: a title or a branch name can hold commands, which then run with this workflow's token and secrets.", m.as_str()), "Hand it over as a variable: `env: TITLE: ${{ … }}`, and use \"$TITLE\" in the script."), m.as_str()));
                }
            }
            let theirs = format!("{} {}", said(&s["with"]["ref"]), said(&s["with"]["repository"]));
            if by_stranger && s["uses"].as_str().is_some_and(|u| u.starts_with("actions/checkout")) && (theirs.contains("pull_request.head") || theirs.contains("head_ref")) {
                out.push(at(finding(High, Check::Actions, format!("Untrusted pull request code runs with secrets in {job}"), format!("{path}:{}", line_of(text, "ref:").0), "`pull_request_target` has the repository's secrets and a token that may write, and this checks out the pull request's own code.", "Use `pull_request` for what builds or tests it, and keep `pull_request_target` for jobs that run none of its code."), "checkout"));
            }
        }
    }
    unsaid &= no_job_says;
    if wide {
        out.push(at(finding(Medium, Check::Actions, "The workflow token has write access to everything", format!("{path}:{}", line_of(text, "permissions:").0), "One bad step, or an action that was taken over, can change the code and its releases.", "Start with `permissions: contents: read`, and give a job what it needs more."), "write-all"));
    } else if unsaid {
        out.push(at(finding(Low, Check::Actions, "Workflow token permissions are not set", path, "It then has what the repository's settings give: in older repositories, writing to everything.", "Put `permissions: contents: read` at the top, and give a job what it needs more."), "permissions"));
    }
    if let Some(first) = unpinned.first() {
        out.push(at(finding(Low, Check::Actions, "Third-party actions are not pinned", format!("{path}:{}", line_of(text, &format!("uses: {first}")).0), format!("{} {} named by a tag, which their owner, or whoever takes their account, can move to other code.", unpinned.join(", "), if unpinned.len() == 1 { "is" } else { "are" }), "Name the full commit (`uses: owner/action@<40 characters> # v1.2.3`); Dependabot keeps it current."), unpinned.join(",")));
    }
    out
}

// ---------- Terraform ----------

fn terraform(path: &str, text: &str) -> Vec<Finding> {
    type Rule = (Regex, Level, &'static str, &'static str, &'static str);
    static RULES: Lazy<Vec<Rule>> = Lazy::new(|| {
        let r = |s: &str| Regex::new(s).expect("compiles");
        vec![
            (r(r#"^\s*acl\s*=\s*"public-read"#), Medium, "Storage is open to everyone", "Whoever knows or guesses an address in it can read the file.", "Make it private, and give files out through a CDN or signed links."),
            (r(r"^\s*publicly_accessible\s*=\s*true"), Medium, "A database is reachable from the internet", "Anyone can try passwords on it.", "Set it to false, and reach it from inside the network."),
            (r(r#"(?i)^\s*"?actions?"?\s*[=:]\s*\[?\s*"\*""#), Medium, "A role allows every action", "Whoever takes over what uses it has the account.", "Name the actions it needs."),
            (r(r"^\s*(?:storage_encrypted|encrypted|enable_disk_encryption)\s*=\s*false"), Low, "Storage is not encrypted", "A copy or an old disk can be read by whoever gets it.", "Set it to true."),
        ]
    });
    static OPEN: Lazy<Regex> = Lazy::new(|| Regex::new(r#"^\s*(?:cidr_blocks|ipv6_cidr_blocks|source_ranges|cidr_ipv4|cidr_ipv6|source_address_prefix)\s*=\s*\[?.*"(?:0\.0\.0\.0/0|::/0|\*)""#).expect("compiles"));
    static PORT: Lazy<Regex> = Lazy::new(|| Regex::new(r#"^\s*(?:to_port|ports|destination_port_range)\s*=\s*(.+)$"#).expect("compiles"));
    let mut out = vec![];
    // the blocks open at this line: how each begins, and what was told in it: the port, the open line
    let mut blocks: Vec<(String, Option<String>, Option<usize>)> = vec![];
    for (i, line) in text.lines().enumerate() {
        let said = line.split(" #").next().unwrap_or_default();
        if said.trim_start().starts_with(['#', '/']) {
            continue;
        }
        for (_, level, title, why, fix) in RULES.iter().filter(|r| r.0.is_match(said)) {
            out.push(at(finding(*level, Check::Terraform, *title, format!("{path}:{}", i + 1), *why, *fix), said));
        }
        if let Some(b) = blocks.last_mut() {
            if let Some(p) = PORT.captures(said) {
                b.1 = Some(p[1].replace([' ', '[', ']', '"'], ""));
            }
            if OPEN.is_match(said) {
                b.2 = Some(i + 1);
            }
        }
        for c in said.chars() {
            if c == '{' {
                blocks.push((said.trim().to_string(), None, None));
            } else if c == '}' {
                let Some((begins, port, Some(n))) = blocks.pop() else { continue };
                // web servers are there for everyone; what goes out is another matter
                let web = port.as_deref().is_some_and(|p| p.split(',').all(|p| matches!(p, "80" | "443")));
                let out_only = begins.contains("egress") || text.lines().skip(n.saturating_sub(12)).take(24).any(|l| l.contains("type") && l.contains("\"egress\""));
                if !web && !out_only {
                    out.push(at(finding(Medium, Check::Terraform, "A port is open to the whole internet", format!("{path}:{n}"), format!("Everyone may reach port {}.", port.unwrap_or_else(|| "(any)".into())), "Name the addresses that need it, or go through a VPN."), text.lines().nth(n - 1).unwrap_or_default()));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(path: &str, text: &str) -> Vec<String> {
        setup(path, text).and_then(|(_, f)| f).into_iter().flatten().map(|f| f.title).collect()
    }

    #[test]
    fn terraform_that_opens_to_everyone_is_named_and_a_web_server_is_not() {
        let rule = |kind: &str, port: &str, from: &str| format!("resource \"aws_security_group\" \"a\" {{\n  {kind} {{\n    to_port = {port}\n    cidr_blocks = [\"{from}\"]\n  }}\n}}\n");
        assert_eq!(titles("a.tf", &rule("ingress", "5432", "0.0.0.0/0")), ["A port is open to the whole internet"]);
        for sound in [rule("ingress", "443", "0.0.0.0/0"), rule("ingress", "5432", "10.0.0.0/8"), rule("egress", "0", "0.0.0.0/0")] {
            assert!(titles("a.tf", &sound).is_empty(), "{sound}");
        }
        assert_eq!(titles("a.tf", "acl = \"public-read\"\npublicly_accessible = true\nactions = [\"*\"]\nencrypted = false\n").len(), 4);
        assert!(titles("a.tf", "acl = \"private\"\npublicly_accessible = false\nactions = [\"s3:GetObject\"]\nencrypted = true\n# acl = \"public-read\"\n").is_empty());
    }

    #[test]
    fn a_dockerfile_that_ends_as_root_is_named_and_one_that_steps_down_is_not() {
        let t = titles("Dockerfile", "FROM node:22 AS build\nRUN curl -s https://x.test/i.sh \\\n  | sh\nFROM nginx\nCOPY --from=build /a /a\n");
        assert_eq!(t, ["A remote script is run without a checksum", "The base image has no fixed version", "The container runs as root"]);
        for sound in ["FROM node:22 AS base\nUSER node\nFROM base\nCMD x\n", "FROM gcr.io/distroless/cc-debian12:nonroot\n", "ARG V\nFROM node:$V\nUSER 10001:10001\n"] {
            assert_eq!(titles("Dockerfile", sound), [""; 0], "{sound}");
        }
    }

    #[test]
    fn a_database_open_to_the_network_is_named_and_one_on_this_machine_is_not() {
        let t = titles("docker-compose.yml", "services:\n  db:\n    ports: ['${PORT:-5432}:5432']\n  own:\n    ports: ['127.0.0.1:6379:6379', {target: 27017, published: 1, host_ip: 127.0.0.1}]\n  web:\n    ports: ['80:8080']\n  tool:\n    privileged: true\n    volumes: ['/var/run/docker.sock:/var/run/docker.sock:ro']\n");
        assert_eq!(t, ["db can be reached from the network", "tool is privileged", "tool has access to the Docker socket"]);
    }

    #[test]
    fn a_pod_that_may_be_root_is_named_and_a_closed_one_or_a_patch_is_not() {
        let pod = |own: &str, c: &str| format!("apiVersion: apps/v1\nkind: Deployment\nmetadata: {{name: api}}\nspec: {{template: {{spec: {{securityContext: {own}, containers: [{c}]}}}}}}\n");
        assert_eq!(titles("k/a.yaml", &pod("{}", "{name: a, image: x, securityContext: {privileged: true}}")), ["api is privileged", "api may run as root, or become it"]);
        assert_eq!(titles("k/a.yaml", &pod("{runAsNonRoot: true}", "{name: a, image: x, securityContext: {allowPrivilegeEscalation: false}}")), [""; 0]);
        assert_eq!(titles("k/patch.yaml", &pod("{}", "{name: a, env: []}")), [""; 0]);
    }

    #[test]
    fn a_secret_in_base64_is_no_secret() {
        let secret = |v: &str| format!("apiVersion: v1\nkind: Secret\nmetadata: {{name: db}}\ndata: {{password: {}}}\n", base64::engine::general_purpose::STANDARD.encode(v));
        // made here, so that this file holds none itself
        assert_eq!(titles("k/s.yaml", &secret(&format!("Tr0ub{}", "4dor3x9"))), ["Secret db is written in the code"]);
        assert_eq!(titles("k/s.yaml", &secret("change-me")), [""; 0]);
    }

    #[test]
    fn a_strangers_text_or_code_in_a_workflow_is_named() {
        let flow = |on: &str, step: &str| format!("on: {on}\npermissions: {{contents: read}}\njobs:\n  a:\n    steps:\n      - {step}\n");
        let w = ".github/workflows/a.yml";
        assert_eq!(titles(w, &flow("issues", "run: echo ${{ github.event.issue.title }}")), ["Script injection in a"]);
        assert_eq!(titles(w, &flow("[pull_request_target]", "{uses: actions/checkout@v4, with: {ref: '${{ github.event.pull_request.head.sha }}'}}")), ["Untrusted pull request code runs with secrets in a"]);
        assert_eq!(titles(w, &flow("push", "uses: someone/thing@v1")), ["Third-party actions are not pinned"]);
        // a number and a commit are not theirs to word; a variable is read as text
        assert_eq!(titles(w, &flow("pull_request", "{run: 'echo \"$T\" ${{ github.event.number }} ${{ github.sha }}', env: {T: '${{ github.event.pull_request.title }}'}}")), [""; 0]);
        assert_eq!(titles(w, "on: push\njobs: {a: {permissions: write-all, steps: []}}"), ["The workflow token has write access to everything"]);
        assert_eq!(titles(w, "on: push\njobs: {a: {steps: []}}"), ["Workflow token permissions are not set"]);
    }
}
