//! What a package's programs may be called on the system bus, for bus-daemon,
//! which reads no XML: usr/share/bus-daemon/system.d/<package>.toml, made from
//! the policies the package has for dbus-daemon (dbus-1/system.d/*.conf) when
//! it's packed. Its rules are fewer. What they can't say is left out, always
//! so that less is allowed, and named in a comment.

use crate::services::{self, Ready};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const POLICIES: [&str; 2] = ["usr/share/dbus-1/system.d", "etc/dbus-1/system.d"];
const HERE: &str = "usr/share/bus-daemon/system.d";

type Attrs = BTreeMap<String, String>;

/// An opening tag, and whether it closes itself; or a closing one.
#[derive(Debug, PartialEq)]
enum Tag {
    Open(String, Attrs, bool),
    Close(String),
}

/// The tags of an XML file. Text between them is nothing here.
fn tags(xml: &str) -> Result<Vec<Tag>> {
    let mut out = vec![];
    let mut rest = xml;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        let skip = |from: &str, to: &str| rest.starts_with(from).then(|| rest.find(to).map(|e| e + to.len()).with_context(|| format!("{from} has no end")));
        if let Some(end) = skip("<!--", "-->").or_else(|| skip("<?", "?>")).or_else(|| skip("<!", ">")) {
            let end = end?;
            if rest[..end].contains('[') && rest.starts_with("<!DOCTYPE") {
                bail!("it declares things of its own");
            }
            rest = &rest[end..];
            continue;
        }
        if let Some(r) = rest.strip_prefix("</") {
            let (name, after) = r.split_once('>').context("a tag has no end")?;
            out.push(Tag::Close(name.trim().into()));
            rest = after;
            continue;
        }
        let word = |s: &str| s.find(|c: char| c.is_whitespace() || "=/>".contains(c)).unwrap_or(s.len());
        let n = word(&rest[1..]);
        let name = rest[1..1 + n].to_string();
        rest = &rest[1 + n..];
        let mut attrs = Attrs::new();
        loop {
            rest = rest.trim_start();
            if let Some(r) = rest.strip_prefix("/>") {
                out.push(Tag::Open(name, attrs, true));
                rest = r;
                break;
            }
            if let Some(r) = rest.strip_prefix('>') {
                out.push(Tag::Open(name, attrs, false));
                rest = r;
                break;
            }
            let n = word(rest);
            let key = rest[..n].to_string();
            let r = rest[n..].trim_start().strip_prefix('=').map(str::trim_start).filter(|_| !key.is_empty()).with_context(|| format!("the tag {name} is broken"))?;
            let quote = r.chars().next().filter(|c| "\"'".contains(*c)).with_context(|| format!("{key} has no quotes"))?;
            let (value, after) = r[1..].split_once(quote).with_context(|| format!("{key} has no end"))?;
            attrs.insert(key, value.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&"));
            rest = after;
        }
    }
    Ok(out)
}

/// Who a policy is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Who {
    All,
    User(String),
    Group(String),
    Console,
}

#[derive(Debug, Clone)]
struct Rule {
    who: Who,
    allow: bool,
    attrs: Attrs,
}

impl Rule {
    fn get(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }

    /// About calling something: not signals, answers or what one receives.
    fn calls(&self) -> bool {
        self.attrs.keys().any(|k| k.starts_with("send_")) && self.get("send_type").is_none_or(|t| t == "method_call" || t == "*") && self.get("send_requested_reply").is_none()
    }
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.who {
            Who::All => write!(f, "everyone: ")?,
            Who::User(u) => write!(f, "user {u}: ")?,
            Who::Group(g) => write!(f, "group {g}: ")?,
            Who::Console => write!(f, "whoever is at the console: ")?,
        }
        write!(f, "{}", if self.allow { "allow" } else { "deny" })?;
        self.attrs.iter().try_for_each(|(k, v)| write!(f, " {k}={v:?}"))
    }
}

fn rules(xml: &str) -> Result<Vec<Rule>> {
    let (mut out, mut last, mut who, mut kept) = (vec![], vec![], None, false);
    for t in tags(xml)? {
        match t {
            Tag::Open(n, a, closed) if n == "policy" => {
                kept = a.get("context").is_some_and(|c| c == "mandatory");
                who = Some(match (a.get("user"), a.get("group"), a.get("at_console")) {
                    (Some(u), ..) if u != "*" => Who::User(u.clone()),
                    (_, Some(g), _) if g != "*" => Who::Group(g.clone()),
                    (_, _, Some(_)) => Who::Console,
                    _ => Who::All,
                })
                .filter(|_| !closed);
            }
            Tag::Close(n) if n == "policy" => who = None,
            Tag::Open(n, attrs, _) if n == "allow" || n == "deny" => {
                let Some(who) = who.clone() else { bail!("a rule outside any policy") };
                // Mandatory ones hold whatever the others say.
                if kept { &mut last } else { &mut out }.push(Rule { who, allow: n == "allow", attrs });
            }
            Tag::Open(n, ..) if n == "include" || n == "includedir" => bail!("it includes other files"),
            _ => {}
        }
    }
    out.extend(last);
    Ok(out)
}

/// What some may call on a name.
#[derive(Debug, Default, Clone, PartialEq)]
struct Calls {
    all: bool,
    /// Interface.Method or Interface.*
    some: BTreeSet<String>,
    /// Not these, whatever `all` and `some` say.
    not: BTreeSet<String>,
}

/// Whether one of these is part of another: a.b.C of a.b.*
fn within(one: &str, other: &str) -> bool {
    one == other || other.strip_suffix('*').is_some_and(|i| one.strip_prefix(i).is_some_and(|m| !m.contains('.')))
}

/// What `who` may call on `name` by the rules about them alone, the last one
/// that fits first. What can't be said goes to `lost`.
fn calls(rules: &[Rule], who: &Who, name: &str, lost: &mut Vec<String>) -> Calls {
    let mut now = Calls::default();
    for r in rules.iter().filter(|r| r.who == *who && r.calls() && r.get("send_destination").is_none_or(|d| d == name || d == "*")) {
        let known = |k: &String| matches!(k.as_str(), "send_destination" | "send_interface" | "send_member" | "send_type" | "eavesdrop" | "log");
        let (interface, member) = (r.get("send_interface").filter(|i| *i != "*"), r.get("send_member").filter(|m| *m != "*"));
        if r.allow && (!r.attrs.keys().all(known) || (interface.is_none() && member.is_some())) {
            lost.push(format!("{r}"));
            continue;
        }
        // Of a "deny" the parts that can't be said go, and it denies more.
        let what = interface.map(|i| format!("{i}.{}", member.unwrap_or("*")));
        match (r.allow, what) {
            // Only when it is about a name: else it's the bus's own business.
            (_, None) if r.get("send_destination").is_none() && r.allow => lost.push(format!("{r}")),
            (true, None) => now = Calls { all: true, ..Calls::default() },
            (false, None) => now = Calls::default(),
            (true, Some(w)) => {
                let whole = format!("{}.*", interface.unwrap_or_default());
                now.not.retain(|n| if w == whole { !within(n, &whole) } else { *n != w });
                if now.not.contains(&whole) {
                    lost.push(format!("{r}"));
                } else if !now.all {
                    now.some.insert(w);
                }
            }
            (false, Some(w)) => {
                now.some.retain(|s| !within(s, &w));
                if now.all || now.some.contains(&format!("{}.*", interface.unwrap_or_default())) {
                    now.not.insert(w);
                }
            }
        }
    }
    now
}

fn bus_name(n: &str) -> bool {
    n.len() <= 255 && n.contains('.') && n.split('.').all(|p| !p.is_empty() && !p.starts_with(|c: char| c.is_ascii_digit()) && p.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)))
}

/// A list as TOML has it, on one line or, when long, one each.
fn list(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|i| toml::Value::String(i.clone()).to_string()).collect();
    let line = format!("[{}]", items.join(", "));
    if line.len() <= 100 { line } else { format!("[\n{}]", items.iter().map(|i| format!("  {i},\n")).collect::<String>()) }
}

/// The file for these policies. `starts`: what says that a name's program can
/// be started on demand, and the service that does it where one was found.
fn make(from: &[String], rules: &[Rule], starts: &BTreeMap<String, Result<String, String>>) -> Option<String> {
    let mut names: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut said: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut nameless = vec![];
    for r in rules.iter().filter(|r| r.allow) {
        let Some(n) = r.get("own").or(r.get("own_prefix")) else { continue };
        if !bus_name(n) {
            nameless.push(format!("{r}"));
            continue;
        }
        let owners = names.entry(n).or_default();
        match &r.who {
            Who::User(u) => _ = owners.insert(if u == "0" { "root".into() } else { u.clone() }),
            _ => said.entry(n).or_default().push(format!("{r}")),
        }
        if r.get("own_prefix").is_some() {
            said.entry(n).or_default().push(format!("{r}, for the names under {n}"));
        }
    }
    if names.is_empty() {
        return None;
    }
    let mut out = format!("# Made by package-build from {},\n# for bus-daemon. To have a name otherwise, write it in\n# /etc/bus-daemon/system.toml.\n", from.join(", "));
    for l in &nameless {
        out += &format!("# Left out: {l}\n");
    }
    for (name, owners) in &names {
        let mut lost = said.remove(name).unwrap_or_default();
        let everyone = calls(rules, &Who::All, name, &mut lost);
        let (mut callers, mut shut) = (vec![], false);
        let others: BTreeSet<&Who> = rules.iter().map(|r| &r.who).filter(|w| **w != Who::All).collect();
        for who in others {
            let word = match who {
                Who::User(u) if u == "root" || u == "0" || owners.contains(u) => continue,
                Who::User(u) => u.clone(),
                Who::Group(g) => format!("@{g}"),
                _ => String::new(),
            };
            let theirs = calls(rules, who, name, &mut lost);
            let mine: Vec<&Rule> = rules.iter().filter(|r| r.who == *who && r.calls() && r.get("send_destination").is_some_and(|d| d == *name)).collect();
            let full = theirs.all && theirs.not.is_empty();
            shut |= !full && mine.iter().any(|r| !r.allow);
            if full && !word.is_empty() {
                callers.push(word);
            } else if theirs.all || !theirs.some.is_subset(&everyone.some) && !everyone.all {
                lost.extend(mine.iter().filter(|r| r.allow).map(|r| format!("{r}")));
            }
        }
        if everyone.all && shut {
            lost.push("everyone but those: only who is listed is let in".into());
        }
        if everyone.all && !shut && !everyone.not.is_empty() && !callers.is_empty() {
            // With `callers`, others would be let in only to what is `open`.
            lost.push(format!("{} may call what is closed too", callers.join(", ")));
        }
        out.push('\n');
        lost.dedup();
        for l in lost {
            out += &format!("# Left out: {l}\n");
        }
        let start = starts.get(*name);
        if let Some(Err(why)) = start {
            out += &format!("# Isn't started on demand: {why}\n");
        }
        out += &format!("[names.\"{name}\"]\n");
        let owners: Vec<String> = if owners.is_empty() { vec!["root".into()] } else { owners.iter().cloned().collect() };
        out += &if let [one] = &owners[..] { format!("owner = {}\n", toml::Value::String(one.clone())) } else { format!("owner = {}\n", list(&owners)) };
        if let Some(Ok(s)) = start {
            out += &format!("service = \"{s}\"\n");
        }
        if !everyone.all || shut {
            if !callers.is_empty() || everyone.some.is_empty() {
                out += &format!("callers = {}\n", list(&callers));
            }
            if !everyone.some.is_empty() {
                out += &format!("open = {}\n", list(&everyone.some.into_iter().collect::<Vec<_>>()));
            }
        }
        if !everyone.not.is_empty() && !shut {
            out += &format!("closed = {}\n", list(&everyone.not.into_iter().collect::<Vec<_>>()));
        }
    }
    Some(out)
}

/// The names the package's system-services files say can be started on demand,
/// each with the service of ours that runs the same.
fn starts(dir: &Path) -> Result<BTreeMap<String, Result<String, String>>> {
    let ours: Vec<_> = services::read(dir)?.into_iter().filter(|s| !s.user_mode).collect();
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir.join("usr/share/dbus-1/system-services")).into_iter().flatten().flatten() {
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        let get = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(k)?.trim_start().strip_prefix('=')).map(str::trim).unwrap_or("");
        let (name, unit, exec) = (get("Name"), get("SystemdService").trim_end_matches(".service"), get("Exec"));
        let program = exec.split_whitespace().next().and_then(|p| p.rsplit('/').next()).filter(|p| !matches!(*p, "false" | "true")).unwrap_or("");
        let runs = |s: &services::Service, what: &str| s.run.iter().flatten().any(|w| w.split(|c: char| c.is_whitespace() || "/;".contains(c)).any(|p| p == what));
        let found = if unit.starts_with("dbus-") && program.is_empty() {
            // Such a unit is there only when somebody enabled it.
            Err("its project does that only for a service that is enabled".into())
        } else {
            let by = |f: &dyn Fn(&services::Service) -> bool| {
                let l: Vec<_> = ours.iter().filter(|s| f(s)).collect();
                if let [one] = l[..] { Some(one.name.clone()) } else { None }
            };
            by(&|s| s.name == unit)
                .or_else(|| by(&|s| s.ready == Ready::Bus(name.into())))
                .or_else(|| by(&|s| !program.is_empty() && runs(s, program)))
                .ok_or_else(|| "the package has no service for it".into())
        };
        out.insert(name.to_string(), found);
    }
    Ok(out)
}

/// The file for a package's files in `dir`; none where it has no names.
pub fn text(dir: &Path) -> Result<Option<String>> {
    let (mut from, mut all) = (vec![], vec![]);
    for at in POLICIES {
        let mut files: Vec<_> = std::fs::read_dir(dir.join(at)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "conf")).collect();
        files.sort();
        for f in files {
            let name = format!("/{at}/{}", f.file_name().unwrap_or_default().to_string_lossy());
            match std::fs::read_to_string(&f).map_err(anyhow::Error::from).and_then(|t| rules(&t)) {
                Ok(r) => {
                    all.extend(r);
                    from.push(name);
                }
                Err(e) => eprintln!("    warning: {name}: no names for bus-daemon made from it: {e:#}"),
            }
        }
    }
    if all.is_empty() { Ok(None) } else { Ok(make(&from, &all, &starts(dir)?)) }
}

/// Write it, unless the package has names there.
pub fn add(dir: &Path, package: &str) -> Result<()> {
    if !dir.join(HERE).is_dir()
        && let Some(text) = text(dir)?
    {
        let to = dir.join(HERE).join(format!("{package}.toml"));
        std::fs::create_dir_all(to.parent().unwrap())?;
        std::fs::write(&to, text).with_context(|| format!("writing {}", to.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: &str = r#"<?xml version="1.0"?>
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <!-- <allow own="org.x.No"/> -->
  <policy user="root"><allow own="org.x.Y"/><allow send_destination="org.x.Y"/></policy>
  <policy user='yd'>
    <allow own="org.x.Y"/>
  </policy>
  <policy group="wheel"><allow send_destination="org.x.Y"/></policy>
  <policy at_console="true"><allow send_destination="org.x.Y"/></policy>
  <policy context="default">
    <deny own="org.x.Y"/>
    <deny send_destination="org.x.Y"/>
    <allow send_destination="org.x.Y" send_interface="org.x.Y"/>
    <deny send_destination="org.x.Y" send_interface="org.x.Y" send_member="Quit"/>
    <allow send_destination="org.x.Y" send_interface="org.x.Z" send_member="Look"/>
    <allow send_destination="org.x.Y" send_path="/p" send_interface="org.x.P"/>
    <allow receive_sender="org.x.Y"/>
  </policy>
</busconfig>"#;

    fn from(xml: &str) -> Option<String> {
        make(&["/x.conf".into()], &rules(xml).unwrap(), &BTreeMap::new())
    }

    fn default(rules: &str) -> toml::Table {
        let text = from(&format!("<busconfig><policy user=\"root\"><allow own=\"org.x.Y\"/></policy><policy context=\"default\">{rules}</policy></busconfig>")).unwrap();
        text.parse::<toml::Table>().unwrap()["names"]["org.x.Y"].as_table().unwrap().clone()
    }

    #[test]
    fn a_policy() {
        let text = from(POLICY).unwrap();
        let want: toml::Table = "[names.\"org.x.Y\"]\nowner = [\"root\", \"yd\"]\ncallers = [\"@wheel\"]\nopen = [\"org.x.Y.*\", \"org.x.Z.Look\"]\nclosed = [\"org.x.Y.Quit\"]\n".parse().unwrap();
        assert_eq!(text.parse::<toml::Table>().unwrap(), want, "{text}");
        assert!(text.contains("# Left out: everyone: allow send_destination=\"org.x.Y\" send_interface=\"org.x.P\" send_path=\"/p\""), "{text}");
        assert!(text.contains("# Left out: whoever is at the console: allow"), "{text}");
        assert_eq!(text.matches("Left out").count(), 2, "{text}");
    }

    #[test]
    fn who_is_let_in() {
        let keys = |t: &toml::Table| t.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
        let y = "send_destination=\"org.x.Y\"";
        for (rules, want) in [
            (String::new(), r#"callers=[] owner="root""#),
            (format!("<allow {y}/>"), r#"owner="root""#),
            (format!("<allow {y}/><deny {y}/>"), r#"callers=[] owner="root""#),
            (format!("<allow {y}/><deny {y} send_interface=\"a.b\" send_member=\"C\"/>"), r#"closed=["a.b.C"] owner="root""#),
            (format!("<allow {y}/><deny {y} send_interface=\"a.b\"/><allow {y} send_interface=\"a.b\" send_member=\"C\"/>"), r#"closed=["a.b.*"] owner="root""#),
            (format!("<allow {y} send_interface=\"a.b\"/><deny {y} send_interface=\"a.b\"/>"), r#"callers=[] owner="root""#),
            (format!("<allow {y} send_type=\"signal\"/><allow send_interface=\"a.b\"/>"), r#"open=["a.b.*"] owner="root""#),
            // A part it can't say makes a "deny" wider, never narrower.
            (format!("<allow {y}/><deny {y} send_path=\"/p\"/>"), r#"callers=[] owner="root""#),
            (format!("<allow {y}/><deny {y} send_member=\"C\"/>"), r#"callers=[] owner="root""#),
        ] {
            assert_eq!(keys(&default(&rules)), want, "{rules}");
        }
    }

    #[test]
    fn names_it_leaves_out() {
        assert_eq!(from("<busconfig><policy context=\"default\"><allow send_destination=\"org.x.Y\"/></policy></busconfig>"), None);
        // Anyone may take it there; here somebody has to be named.
        let t = from("<busconfig><policy context=\"default\"><allow own=\"org.x.Y\"/><allow own_prefix=\"org.x.P\"/></policy></busconfig>").unwrap();
        assert_eq!(t.matches("owner = \"root\"").count(), 2, "{t}");
        assert!(t.contains("# Left out: everyone: allow own=\"org.x.Y\"") && t.contains("the names under org.x.P"), "{t}");
        for bad in ["<busconfig><policy", "<!DOCTYPE x [<!ENTITY a \"b\">]><busconfig/>", "<busconfig><policy user=root></policy></busconfig>", "<busconfig><includedir>x</includedir></busconfig>"] {
            assert!(rules(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_package() {
        let dir = std::env::temp_dir().join(format!("package-build-busnames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let write = |p: &str, t: &str| {
            std::fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            std::fs::write(dir.join(p), t).unwrap();
        };
        write("usr/share/dbus-1/system.d/y.conf", POLICY);
        write("usr/share/dbus-1/system-services/org.x.Y.service", "[D-BUS Service]\nName=org.x.Y\nExec=/usr/lib/yd --bus\nUser=root\n");
        write("usr/lib/supervisor/other.toml", "run = \"/usr/lib/other\"\n");
        write("usr/lib/supervisor/why.toml", "run = \"/usr/lib/init-sv/dbus-ready org.x.Y /usr/lib/yd\"\nready = \"fd:4\"\n");
        let made = dir.join("usr/share/bus-daemon/system.d/y.toml");
        let text = || {
            let _ = std::fs::remove_dir_all(dir.join("usr/share/bus-daemon"));
            add(&dir, "y").unwrap();
            std::fs::read_to_string(&made).unwrap()
        };
        assert!(text().contains("\nservice = \"why\"\n"));
        write("usr/share/dbus-1/system-services/org.x.Y.service", "[D-BUS Service]\nName=org.x.Y\nExec=/bin/false\nSystemdService=dbus-org.x.Y.service\n");
        assert!(!text().contains("\nservice ="));
        // The package's own stays.
        std::fs::write(&made, "mine").unwrap();
        add(&dir, "y").unwrap();
        assert_eq!(std::fs::read_to_string(&made).unwrap(), "mine");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
