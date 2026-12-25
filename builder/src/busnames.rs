//! What a package's programs may be called on the system bus, for bus-daemon,
//! which reads no XML: usr/share/bus-daemon/system.d/<package>.toml, made from
//! the policies the package has for dbus-daemon (dbus-1/system.d/*.conf) when
//! it's packed. Its rules are fewer. What they can't say is left out, always
//! so that less is allowed, and named in a comment.
//! dbus-daemon starts programs itself, by dbus-1/system-services; bus-daemon
//! has init-sv do it. Where the package has no service file for such a name,
//! one is made from that too. The other inits come with dbus-daemon.

use crate::services::{self, Ready};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const POLICIES: [&str; 2] = ["usr/share/dbus-1/system.d", "etc/dbus-1/system.d"];
const HERE: &str = "usr/share/bus-daemon/system.d";
const STARTS: &str = "usr/share/dbus-1/system-services";
const SERVICES: &str = "usr/lib/supervisor";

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

/// A service file for a name that D-Bus starts by `exec`.
fn service(from: &str, name: &str, service: &str, exec: &str, user: &str) -> Result<String> {
    let text = |s: &str| toml::Value::String(s.into()).to_string();
    let mut out = format!("# Made by package-build from {from}:\n# bus-daemon has it started when {name} is called.\n# To change it, copy it to /etc/supervisor.\n");
    out += &format!("description = {}\n", text(&format!("{name}, started when it's called")));
    out += &format!("run = {}\nready = \"fd:4\"\nneeds = [\"dbus\"]\n", text(&format!("/usr/lib/init-sv/dbus-ready {name} {exec}")));
    if !matches!(user, "" | "root" | "0") {
        out += &format!("user = {}\n", text(user));
    }
    // The next call starts it again.
    out += "restart = \"never\"\n";
    services::parse(service, false, from, out.parse()?)?;
    Ok(out)
}

/// The names of `names` that the package's system-services files say can be
/// started on demand, each with the service that runs the same: one of ours,
/// or else one made here. Those are the second part, by name.
fn starts(dir: &Path, names: &BTreeSet<&str>) -> Result<(BTreeMap<String, Result<String, String>>, BTreeMap<String, String>)> {
    let ours: Vec<_> = services::read(dir)?.into_iter().filter(|s| !s.user_mode).collect();
    let (mut out, mut made) = (BTreeMap::new(), BTreeMap::new());
    let mut files: Vec<_> = std::fs::read_dir(dir.join(STARTS)).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort();
    // (unit, program) of those made here: several names can be one program's.
    let mut same: Vec<(String, String, String)> = vec![];
    let mut later = vec![];
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let get = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(k)?.trim_start().strip_prefix('=')).map(str::trim).unwrap_or("");
        let (name, unit, exec) = (get("Name"), get("SystemdService").trim_end_matches(".service"), get("Exec"));
        if !names.contains(name) {
            continue;
        }
        let program = exec.split_whitespace().next().and_then(|p| p.rsplit('/').next()).filter(|p| !matches!(*p, "false" | "true")).unwrap_or("");
        let runs = |s: &services::Service, what: &str| s.run.iter().flatten().any(|w| w.split(|c: char| c.is_whitespace() || "/;".contains(c)).any(|p| p == what));
        if unit.starts_with("dbus-") && program.is_empty() {
            // Such a unit is there only when somebody enabled it.
            out.insert(name.to_string(), Err("its project does that only for a service that is enabled".into()));
            continue;
        }
        let by = |f: &dyn Fn(&services::Service) -> bool| {
            let l: Vec<_> = ours.iter().filter(|s| f(s)).collect();
            if let [one] = l[..] { Some(one.name.clone()) } else { None }
        };
        let found = by(&|s| s.name == unit || s.provides.iter().any(|p| p == unit))
            .or_else(|| by(&|s| s.ready == Ready::Bus(name.into())))
            .or_else(|| by(&|s| !program.is_empty() && runs(s, program)));
        if let Some(s) = found {
            out.insert(name.to_string(), Ok(s));
        } else if program.is_empty() {
            later.push((name.to_string(), unit.to_string()));
        } else if let Some((.., s)) = same.iter().find(|(u, e, _)| !unit.is_empty() && u == unit && e == exec) {
            out.insert(name.to_string(), Ok(s.clone()));
        } else {
            // Named as its unit is, where that is a name of its own.
            let free = |n: &str| !ours.iter().any(|s| s.name == n) && !made.contains_key(n);
            let own = !unit.is_empty() && !unit.starts_with("dbus-") && !unit.contains('@') && free(unit);
            let called = if own { unit } else { name };
            let from = format!("/{STARTS}/{}", f.file_name().unwrap_or_default().to_string_lossy());
            let one = if free(called) { service(&from, name, called, exec, get("User")) } else { Err(anyhow::anyhow!("a service has its name")) };
            out.insert(name.to_string(), match one {
                Ok(text) => {
                    made.insert(called.to_string(), text);
                    same.push((unit.into(), exec.into(), called.into()));
                    Ok(called.to_string())
                }
                Err(e) => Err(format!("no service made from {from}: {e:#}").replace('\n', " ")),
            });
        }
    }
    for (name, unit) in later {
        let one = same.iter().find(|(u, ..)| !unit.is_empty() && *u == unit).map(|(.., s)| s.clone());
        out.insert(name, one.ok_or_else(|| "the package has no service for it".into()));
    }
    Ok((out, made))
}

/// The files for a package's files in `dir`, by path: its names as
/// `package`.toml, and the services made for them. None where it has no names.
pub fn files(dir: &Path, package: &str) -> Result<Vec<(String, String)>> {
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
    let names = all.iter().filter(|r| r.allow).filter_map(|r| r.get("own").or(r.get("own_prefix"))).collect();
    let (starts, made) = starts(dir, &names)?;
    let Some(text) = make(&from, &all, &starts) else { return Ok(vec![]) };
    let mut out = vec![(format!("{HERE}/{package}.toml"), text)];
    out.extend(made.into_iter().map(|(n, t)| (format!("{SERVICES}/{n}.toml"), t)));
    Ok(out)
}

const SESSION_HERE: &str = "usr/share/bus-daemon/session.d";
const SESSION_STARTS: &str = "usr/share/dbus-1/services";
const USER_SERVICES: &str = "usr/lib/supervisor/user";
/// Names bus-daemon's own session.toml has, with services of its package.
const BUS_DAEMON_HAS: [&str; 6] = [
    "org.freedesktop.portal.Desktop",
    "org.freedesktop.portal.Documents",
    "org.freedesktop.impl.portal.PermissionStore",
    "org.freedesktop.impl.portal.desktop.plain",
    "org.freedesktop.impl.portal.desktop.tui",
    "ca.desrt.dconf",
];

/// The same for a session bus, where any name may be taken and a file is
/// needed only to start a program when its name is called: the names of the
/// package's dbus-1/services files as session.d/`package`.toml, each with one
/// of the package's user services, or one made here from its `Exec`.
pub fn session_files(dir: &Path, package: &str) -> Result<Vec<(String, String)>> {
    let ours: Vec<_> = services::read(dir)?.into_iter().filter(|s| s.user_mode).collect();
    let mut files: Vec<_> = std::fs::read_dir(dir.join(SESSION_STARTS)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "service")).collect();
    files.sort();
    let (mut names, mut made): (BTreeMap<String, String>, BTreeMap<String, String>) = Default::default();
    let (mut from, mut left) = (vec![], vec![]);
    // (program and arguments, service) of those made here: several names can be one program's.
    let mut same: Vec<(String, String)> = vec![];
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let get = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(k)?.trim_start().strip_prefix('=')).map(str::trim).unwrap_or("");
        let (name, unit, exec) = (get("Name"), get("SystemdService").trim_end_matches(".service"), get("Exec"));
        if !bus_name(name) || BUS_DAEMON_HAS.contains(&name) || names.contains_key(name) {
            continue;
        }
        let file = format!("/{SESSION_STARTS}/{}", f.file_name().unwrap_or_default().to_string_lossy());
        let program = exec.split_whitespace().next().and_then(|p| p.rsplit('/').next()).filter(|p| !matches!(*p, "false" | "true")).unwrap_or("");
        let runs = |s: &services::Service, what: &str| s.run.iter().flatten().any(|w| w.split(|c: char| c.is_whitespace() || "/;".contains(c)).any(|p| p == what));
        let by = |f: &dyn Fn(&services::Service) -> bool| {
            let l: Vec<_> = ours.iter().filter(|s| f(s)).collect();
            if let [one] = l[..] { Some(one.name.clone()) } else { None }
        };
        let found = by(&|s| !unit.is_empty() && (s.name == unit || s.provides.iter().any(|p| p == unit)))
            .or_else(|| by(&|s| s.ready == Ready::Bus(name.into())))
            .or_else(|| by(&|s| !program.is_empty() && runs(s, program)))
            .or_else(|| same.iter().find(|(e, _)| e == exec).map(|(_, s)| s.clone()));
        let service = match found {
            Some(s) => s,
            None if program.is_empty() => {
                left.push(format!("{name}: {file} starts no program itself"));
                continue;
            }
            None => {
                let free = |n: &str| !n.is_empty() && !ours.iter().any(|s| s.name == n) && !made.contains_key(n);
                let own = !unit.starts_with("dbus-") && !unit.contains('@') && free(unit);
                let called = if own { unit } else if free(program) { program } else { name };
                let quoted = |s: &str| toml::Value::String(s.into()).to_string();
                let text = format!(
                    "# Made by package-build from {file}:\n# bus-daemon has it started when {name} is called.\n# To change it, copy it to /etc/supervisor/user or ~/.config/supervisor.\ndescription = {}\nrun = {}\nrestart = \"never\"\n",
                    quoted(&format!("{name}, started when it's called")),
                    quoted(exec)
                );
                match text.parse().map_err(anyhow::Error::from).and_then(|t| services::parse(called, true, &file, t)) {
                    Ok(_) if free(called) => {
                        made.insert(called.to_string(), text);
                        same.push((exec.to_string(), called.to_string()));
                        called.to_string()
                    }
                    Ok(_) => {
                        left.push(format!("{name}: a service has its name"));
                        continue;
                    }
                    Err(e) => {
                        left.push(format!("{name}: no service made from {file}: {e:#}").replace('\n', " "));
                        continue;
                    }
                }
            }
        };
        from.push(file);
        names.insert(name.to_string(), service);
    }
    if names.is_empty() {
        return Ok(vec![]);
    }
    let mut text = format!("# Made by package-build from {}.\n# The service bus-daemon has started when a name is called that nobody holds.\n# To change one, write the name in /etc/bus-daemon/session.d or session.toml.\n", from.join(", "));
    for l in &left {
        text += &format!("# Left out: {l}\n");
    }
    for (name, service) in &names {
        text += &format!("\n[names.{}]\nservice = {}\n", toml::Value::String(name.clone()), toml::Value::String(service.clone()));
    }
    let mut out = vec![(format!("{SESSION_HERE}/{package}.toml"), text)];
    out.extend(made.into_iter().map(|(n, t)| (format!("{USER_SERVICES}/{n}.toml"), t)));
    Ok(out)
}

/// Write them, unless the package has names there.
pub fn add(dir: &Path, package: &str) -> Result<()> {
    let mut all = if dir.join(HERE).is_dir() { vec![] } else { files(dir, package)? };
    if !dir.join(SESSION_HERE).is_dir() {
        all.extend(session_files(dir, package)?);
    }
    for (path, text) in all {
        let to = dir.join(path);
        std::fs::create_dir_all(to.parent().unwrap())?;
        std::fs::write(&to, text).with_context(|| format!("writing {}", to.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_names_get_a_user_service() {
        let dir = &std::env::temp_dir().join(format!("package-build-busnames-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(dir);
        let write = |p: &str, t: &str| {
            let to = dir.join(p);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::write(to, t).unwrap();
        };
        write("usr/share/dbus-1/services/org.x.Conf.service", "[D-BUS Service]\nName=org.x.Conf\nExec=/usr/lib/xconfd --quiet\nSystemdService=xconfd.service\n");
        write("usr/share/dbus-1/services/org.x.Conf2.service", "[D-BUS Service]\nName=org.x.Conf2\nExec=/usr/lib/xconfd --quiet\n");
        write("usr/share/dbus-1/services/org.x.Unit.service", "[D-BUS Service]\nName=org.x.Unit\nExec=/bin/false\nSystemdService=x-unit.service\n");
        write("usr/share/dbus-1/services/org.x.Has.service", "[D-BUS Service]\nName=org.x.Has\nExec=/usr/bin/hasd\n");
        write("usr/share/dbus-1/services/ca.desrt.dconf.service", "[D-BUS Service]\nName=ca.desrt.dconf\nExec=/usr/lib/dconf-service\n");
        write("usr/lib/supervisor/user/has.toml", "description = \"Has\"\nrun = \"/usr/bin/hasd\"\n");
        let made = session_files(dir, "x").unwrap();
        let names = &made[0];
        assert_eq!(names.0, "usr/share/bus-daemon/session.d/x.toml");
        let t: toml::Table = names.1.parse().unwrap();
        let service = |n: &str| t["names"][n]["service"].as_str().unwrap().to_string();
        assert_eq!((service("org.x.Conf"), service("org.x.Conf2"), service("org.x.Has")), ("xconfd".into(), "xconfd".into(), "has".into()));
        assert!(t["names"].get("org.x.Unit").is_none() && t["names"].get("ca.desrt.dconf").is_none());
        assert!(names.1.contains("# Left out: org.x.Unit: /usr/share/dbus-1/services/org.x.Unit.service starts no program itself\n"), "{}", names.1);
        assert_eq!(made.len(), 2);
        assert_eq!(made[1].0, "usr/lib/supervisor/user/xconfd.toml");
        assert!(made[1].1.ends_with("run = \"/usr/lib/xconfd --quiet\"\nrestart = \"never\"\n"), "{}", made[1].1);
        add(dir, "x").unwrap();
        assert!(dir.join("usr/lib/supervisor/user/xconfd.toml").is_file() && dir.join("usr/share/bus-daemon/session.d/x.toml").is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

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
        // None of ours runs it: one is made, once for all its names.
        let made_one = dir.join("usr/lib/supervisor/z.toml");
        write("usr/share/dbus-1/system.d/z.conf", "<busconfig><policy user=\"zed\"><allow own=\"org.x.Z\"/><allow own=\"org.x.Z2\"/><allow own=\"org.x.Z3\"/></policy></busconfig>");
        for (n, exec) in [("Z", "/usr/lib/zd \"a b\""), ("Z2", "/usr/lib/zd \"a b\""), ("Z3", "/bin/false"), ("Unknown", "/usr/lib/u")] {
            write(&format!("usr/share/dbus-1/system-services/org.x.{n}.service"), &format!("[D-BUS Service]\nName=org.x.{n}\nExec={exec}\nUser=zed\nSystemdService=z.service\n"));
        }
        assert_eq!(text().matches("service = \"z\"").count(), 3);
        let s = services::read(&dir).unwrap().into_iter().find(|s| s.name == "z").unwrap();
        assert_eq!((s.ready, s.user.as_deref(), s.restart), (Ready::Bus("org.x.Z".into()), Some("zed"), services::Restart::Never));
        assert_eq!(s.run.unwrap().last().unwrap(), "a b");
        assert!(std::fs::read_to_string(&made_one).unwrap().starts_with("# Made by package-build from /usr/share/dbus-1/system-services/org.x.Z.service"));
        assert_eq!(std::fs::read_dir(dir.join("usr/lib/supervisor")).unwrap().count(), 3);
        // A unit that isn't a name of its own; and nothing to run at all.
        std::fs::remove_file(&made_one).unwrap();
        write("usr/share/dbus-1/system-services/org.x.Z.service", "[D-BUS Service]\nName=org.x.Z\nExec=/usr/lib/zd\nSystemdService=dbus-org.x.Z.service\n");
        std::fs::remove_file(dir.join("usr/share/dbus-1/system-services/org.x.Z2.service")).unwrap();
        assert_eq!(text().matches("\nservice = \"org.x.Z\"").count(), 1);
        assert!(!std::fs::read_to_string(dir.join("usr/lib/supervisor/org.x.Z.toml")).unwrap().contains("user ="));
        // The package's own stays.
        std::fs::write(&made, "mine").unwrap();
        add(&dir, "y").unwrap();
        assert_eq!(std::fs::read_to_string(&made).unwrap(), "mine");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
