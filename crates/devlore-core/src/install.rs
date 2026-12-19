//! What `devlore init` writes, as pure functions of text (distribution.md,
//! "Installing into a project"; ADR 0023; issue #13). The command reads the
//! files and writes the results; nothing here touches the disk.
//!
//! - The **stub set** ([`StubSet`]) is `content/stubs.txt`: its version,
//!   which skills get a stub and which roles get a Claude Code agent
//!   wrapper. Every stub and wrapper carries [`stub_marker`] with that
//!   version, so a binary with a newer set can say `init --refresh`.
//! - [`allow_devlore`] adds `Bash(devlore:*)` to `.claude/settings.json`
//!   as a text edit, so every other byte of the file stays as it was.
//! - [`gitignore_add`] adds one line to `.gitignore`.

use std::fmt;

/// The permission rule `init` adds for Claude Code.
pub const CLAUDE_RULE: &str = "Bash(devlore:*)";

/// The line `init` adds to `.gitignore`.
pub const LOCAL_CONFIG_IGNORE: &str = ".devlore/config.local.yaml";

/// The stub set this binary ships: `content/stubs.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubSet {
    /// Bumped whenever a stub or wrapper's text changes.
    pub version: u32,
    /// Skills that get `.agents/skills/devlore-<skill>/SKILL.md`.
    pub skills: Vec<String>,
    /// Roles that get `.claude/agents/devlore-<role>.md`.
    pub agents: Vec<String>,
}

impl StubSet {
    /// Parses `content/stubs.txt`: `key: value` lines (`version`,
    /// `skills`, `agents`, the lists comma-separated), `#` comments.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut version = None;
        let mut skills = None;
        let mut agents = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| format!("stubs.txt: `{line}` is not `key: value`"))?;
            let list = || -> Vec<String> {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            };
            match key.trim() {
                "version" => {
                    version = Some(value.trim().parse::<u32>().map_err(|_| {
                        format!("stubs.txt: version `{}` is not a number", value.trim())
                    })?)
                }
                "skills" => skills = Some(list()),
                "agents" => agents = Some(list()),
                other => return Err(format!("stubs.txt: unknown key `{other}`")),
            }
        }
        Ok(StubSet {
            version: version.ok_or("stubs.txt: no `version`")?,
            skills: skills.unwrap_or_default(),
            agents: agents.unwrap_or_default(),
        })
    }
}

/// `<!-- devlore:stub v<version> -->`: marks a file `init` owns.
pub fn stub_marker(version: u32) -> String {
    format!("<!-- devlore:stub v{version} -->")
}

/// The stub set version in a file's marker, or `None` when the file has no
/// devlore marker (so `init` doesn't own it).
pub fn stub_version(text: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("<!-- devlore:stub v")?;
        rest.strip_suffix("-->")?.trim().parse().ok()
    })
}

/// The `name` and `description` in a SKILL.md's front matter.
pub fn front_matter_field(text: &str, key: &str) -> Option<String> {
    let body = text.strip_prefix("---\n")?;
    let end = body.find("\n---")?;
    body[..end].lines().find_map(|line| {
        let value = line.strip_prefix(key)?.strip_prefix(':')?.trim();
        Some(unquote(value))
    })
}

/// A YAML scalar as written in front matter: `"..."` with `\"` and `\\`
/// escapes, or plain.
fn unquote(value: &str) -> String {
    match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        Some(inner) => {
            let mut out = String::new();
            let mut chars = inner.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }
        None => value.to_string(),
    }
}

/// A double-quoted YAML scalar.
fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The stub for skill `skill` (`spec`), named `devlore-<skill>`, with the
/// bundled skill's description.
pub fn render_stub(skill: &str, description: &str, version: u32) -> String {
    format!(
        "---\nname: devlore-{skill}\ndescription: {}\n---\n{}\n\
         Run `devlore skill load {skill}` and follow the instructions it prints exactly.\n",
        quote(description),
        stub_marker(version)
    )
}

/// The Claude Code agent wrapper for `role`: front matter with the role's
/// description and tool list, and one instruction to load the role from
/// devlore. A reviewing role gets no file-editing tools: it reads and runs
/// `devlore`, it doesn't change the code.
pub fn render_wrapper(role: &str, description: &str, version: u32) -> String {
    format!(
        "---\nname: devlore-{role}\ndescription: {}\ntools: Bash, Read, Grep, Glob\n---\n{}\n\
         You are devlore's `{role}` role. Run `devlore role show {role}` and follow the role it \
         prints exactly; the prompt you were given names the issue or PR and the mode. \
         Submit your result only through the `devlore` command the role names, and never \
         edit files, push, approve or merge.\n",
        quote(description),
        stub_marker(version)
    )
}

/// The first paragraph of a role file after its `# Title`: the role's own
/// one-line description of what it does.
pub fn role_summary(text: &str) -> String {
    let mut lines = text
        .lines()
        .skip_while(|l| l.trim().is_empty() || l.starts_with('#'));
    let mut out = Vec::new();
    for line in lines.by_ref() {
        if line.trim().is_empty() {
            break;
        }
        out.push(line.trim());
    }
    out.join(" ").replace("**", "")
}

/// Why `.claude/settings.json` couldn't be merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(pub String);

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `.claude/settings.json` with [`CLAUDE_RULE`] in `permissions.allow`:
/// `None` when it is there already. `text` is `None` for a missing file.
///
/// The edit is made in the text: the rule is appended to the `allow` list
/// (after its last entry, with the same spacing), or `"allow"` is added as
/// `permissions`' first key, or `"permissions"` as the file's last key.
/// Every other key, value, comment-free byte and the order stay as they
/// were. A file that isn't a JSON object, or whose `permissions` or
/// `allow` has another type, is an error and is never rewritten.
pub fn allow_devlore(text: Option<&str>) -> Result<Option<String>, SettingsError> {
    let Some(text) = text else {
        return Ok(Some(format!(
            "{{\n  \"permissions\": {{\n    \"allow\": [\n      \"{CLAUDE_RULE}\"\n    ]\n  }}\n}}\n"
        )));
    };
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| SettingsError(format!("not valid JSON ({e})")))?;
    let top = value
        .as_object()
        .ok_or_else(|| SettingsError("not a JSON object".into()))?;
    let rule = serde_json::Value::from(CLAUDE_RULE);
    match top.get("permissions") {
        None => {}
        Some(serde_json::Value::Object(p)) => match p.get("allow") {
            None => {}
            Some(serde_json::Value::Array(a)) if a.contains(&rule) => return Ok(None),
            Some(serde_json::Value::Array(_)) => {}
            Some(_) => return Err(SettingsError("`permissions.allow` is not a list".into())),
        },
        Some(_) => return Err(SettingsError("`permissions` is not an object".into())),
    }
    let mut scan = Scan {
        s: text.as_bytes(),
        i: 0,
    };
    scan.ws();
    let root = scan.object()?;
    let entry = format!("\"{CLAUDE_RULE}\"");
    let edit = match root.member("permissions", text) {
        Some(perm) => {
            let perm_obj = perm.object.as_ref().expect("checked: an object");
            match perm_obj.member("allow", text) {
                Some(allow) => {
                    let arr = allow.array.as_ref().expect("checked: a list");
                    match arr.items.last() {
                        Some(&(start, end)) => {
                            let before = text[arr.gap_before_last(start)..start]
                                .trim_start()
                                .trim_start_matches(',');
                            let sep = if before.trim().is_empty() && !before.is_empty() {
                                before
                            } else {
                                " "
                            };
                            (end, format!(",{sep}{entry}"))
                        }
                        None => (arr.open + 1, entry.clone()),
                    }
                }
                None => {
                    let indent = member_indent(text, perm_obj, 4);
                    match perm_obj.members.first() {
                        Some(first) => (first.key_start, format!("\"allow\": [{entry}],{indent}")),
                        None => (perm_obj.open + 1, format!("\"allow\": [{entry}]")),
                    }
                }
            }
        }
        None => {
            let indent = member_indent(text, &root, 2);
            match root.members.last() {
                Some(last) => (
                    last.value_end,
                    format!(",{indent}\"permissions\": {{ \"allow\": [{entry}] }}"),
                ),
                None => (
                    root.open + 1,
                    format!("\"permissions\": {{ \"allow\": [{entry}] }}"),
                ),
            }
        }
    };
    let (at, insert) = edit;
    let mut out = String::with_capacity(text.len() + insert.len());
    out.push_str(&text[..at]);
    out.push_str(&insert);
    out.push_str(&text[at..]);
    debug_assert!(serde_json::from_str::<serde_json::Value>(&out).is_ok());
    Ok(Some(out))
}

/// The whitespace (newline and indent) before `obj`'s first member, or a
/// newline and `fallback` spaces.
fn member_indent(text: &str, obj: &ObjSpan, fallback: usize) -> String {
    match obj.members.first() {
        Some(first) => {
            let before = &text[obj.open + 1..first.key_start];
            if before.trim().is_empty() && !before.is_empty() {
                before.to_string()
            } else {
                " ".into()
            }
        }
        None => format!("\n{}", " ".repeat(fallback)),
    }
}

struct Member {
    key: String,
    key_start: usize,
    value_end: usize,
    object: Option<ObjSpan>,
    array: Option<ArrSpan>,
}

struct ObjSpan {
    open: usize,
    members: Vec<Member>,
}

impl ObjSpan {
    /// The last member named `key` (JSON parsers keep the last duplicate).
    fn member(&self, key: &str, _text: &str) -> Option<&Member> {
        self.members.iter().rev().find(|m| m.key == key)
    }
}

struct ArrSpan {
    open: usize,
    /// Each item's start and end.
    items: Vec<(usize, usize)>,
}

impl ArrSpan {
    /// Where the text between the item before the last and the last starts.
    fn gap_before_last(&self, last_start: usize) -> usize {
        match self.items.len() {
            0 | 1 => self.open + 1,
            n => self.items[n - 2].1,
        }
        .min(last_start)
    }
}

/// A byte scanner over JSON already known to be valid.
struct Scan<'a> {
    s: &'a [u8],
    i: usize,
}

impl Scan<'_> {
    fn err(&self) -> SettingsError {
        SettingsError(format!("unexpected JSON at byte {}", self.i))
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> Result<(), SettingsError> {
        self.ws();
        if self.s.get(self.i) == Some(&b) {
            self.i += 1;
            Ok(())
        } else {
            Err(self.err())
        }
    }

    fn string(&mut self) -> Result<String, SettingsError> {
        let start = self.i;
        self.eat(b'"')?;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'\\' => self.i += 2,
                b'"' => {
                    self.i += 1;
                    let raw =
                        std::str::from_utf8(&self.s[start..self.i]).map_err(|_| self.err())?;
                    return serde_json::from_str(raw).map_err(|_| self.err());
                }
                _ => self.i += 1,
            }
        }
        Err(self.err())
    }

    fn object(&mut self) -> Result<ObjSpan, SettingsError> {
        self.ws();
        let open = self.i;
        self.eat(b'{')?;
        let mut members = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(ObjSpan { open, members });
        }
        loop {
            self.ws();
            let key_start = self.i;
            let key = self.string()?;
            self.eat(b':')?;
            self.ws();
            let (object, array) = match self.s.get(self.i) {
                Some(b'{') => (Some(self.object()?), None),
                Some(b'[') => (None, Some(self.array()?)),
                _ => {
                    self.scalar()?;
                    (None, None)
                }
            };
            members.push(Member {
                key,
                key_start,
                value_end: self.i,
                object,
                array,
            });
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(ObjSpan { open, members });
                }
                _ => return Err(self.err()),
            }
        }
    }

    fn array(&mut self) -> Result<ArrSpan, SettingsError> {
        self.ws();
        let open = self.i;
        self.eat(b'[')?;
        let mut items = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(ArrSpan { open, items });
        }
        loop {
            self.ws();
            let start = self.i;
            self.value()?;
            items.push((start, self.i));
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(ArrSpan { open, items });
                }
                _ => return Err(self.err()),
            }
        }
    }

    fn value(&mut self) -> Result<(), SettingsError> {
        self.ws();
        match self.s.get(self.i) {
            Some(b'{') => self.object().map(drop),
            Some(b'[') => self.array().map(drop),
            _ => self.scalar(),
        }
    }

    fn scalar(&mut self) -> Result<(), SettingsError> {
        if self.s.get(self.i) == Some(&b'"') {
            return self.string().map(drop);
        }
        let start = self.i;
        while self.i < self.s.len() && !b",}] \t\r\n".contains(&self.s[self.i]) {
            self.i += 1;
        }
        if self.i == start {
            Err(self.err())
        } else {
            Ok(())
        }
    }
}

/// `.gitignore` with `line` added, or `None` when it's ignored already (the
/// same line, or with a leading `/`). `text` is `None` for a missing file.
pub fn gitignore_add(text: Option<&str>, line: &str) -> Option<String> {
    let text = text.unwrap_or("");
    let present = text.lines().any(|l| {
        let l = l.trim();
        l == line || l.strip_prefix('/') == Some(line)
    });
    if present {
        return None;
    }
    let mut out = text.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
    out.push('\n');
    Some(out)
}

/// A version as `major.minor.patch` numbers (missing parts are 0, a
/// pre-release or build suffix is ignored).
pub fn parse_version(text: &str) -> Option<[u64; 3]> {
    let core = text
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()?;
    let mut parts = [0u64; 3];
    let mut n = 0;
    for (i, part) in core.split('.').enumerate() {
        if i >= 3 {
            return None;
        }
        parts[i] = part.parse().ok()?;
        n += 1;
    }
    (n > 0).then_some(parts)
}

/// Whether binary `version` satisfies `range`: comma- or space-separated
/// comparisons (`>=0.4`, `<0.8`, `=0.6.2`, a bare version meaning `>=`).
/// A range devlore can't read is an `Err` naming it.
pub fn version_satisfies(version: &str, range: &str) -> Result<bool, String> {
    let have = parse_version(version).ok_or_else(|| format!("bad version `{version}`"))?;
    let mut any = false;
    for part in range.split([',', ' ']).filter(|p| !p.trim().is_empty()) {
        any = true;
        let part = part.trim();
        if part.starts_with(['^', '~']) {
            return Err(format!(
                "`{range}`: `^` and `~` aren't supported; use >=, >, <=, < or ="
            ));
        }
        let (op, rest) = [">=", "<=", "==", ">", "<", "="]
            .iter()
            .find_map(|op| part.strip_prefix(op).map(|r| (*op, r)))
            .unwrap_or((">=", part));
        let want =
            parse_version(rest).ok_or_else(|| format!("`{range}` is not a version range"))?;
        let ok = match op {
            ">=" => have >= want,
            ">" => have > want,
            "<=" => have <= want,
            "<" => have < want,
            _ => have == want,
        };
        if !ok {
            return Ok(false);
        }
    }
    if !any {
        return Err(format!("`{range}` is not a version range"));
    }
    Ok(true)
}

/// The `devlore:` range `init` writes: this binary's `major.minor` and up.
pub fn min_range(version: &str) -> String {
    let [major, minor, _] = parse_version(version).unwrap_or([0, 0, 0]);
    format!(">={major}.{minor}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_set_parses() {
        let set =
            StubSet::parse("# c\nversion: 2\nskills: spec, build\nagents: reviewer\n").unwrap();
        assert_eq!(set.version, 2);
        assert_eq!(set.skills, ["spec", "build"]);
        assert_eq!(set.agents, ["reviewer"]);
        assert!(StubSet::parse("skills: x\n").is_err());
        assert!(StubSet::parse("version: x\n").is_err());
    }

    #[test]
    fn stubs_round_trip_their_version_and_description() {
        let stub = render_stub("spec", "Write a \"spec\".", 3);
        assert_eq!(stub_version(&stub), Some(3));
        assert_eq!(
            front_matter_field(&stub, "name").as_deref(),
            Some("devlore-spec")
        );
        assert_eq!(
            front_matter_field(&stub, "description").as_deref(),
            Some("Write a \"spec\".")
        );
        assert_eq!(stub_version("no marker"), None);
    }

    #[test]
    fn settings_get_the_rule_appended_in_place() {
        let text = "{\n  \"permissions\": {\n    \"allow\": [\n      \"Bash(ls:*)\",\n      \"Bash(git:*)\"\n    ]\n  },\n  \"x\": 1\n}\n";
        let out = allow_devlore(Some(text)).unwrap().unwrap();
        assert_eq!(
            out,
            "{\n  \"permissions\": {\n    \"allow\": [\n      \"Bash(ls:*)\",\n      \"Bash(git:*)\",\n      \"Bash(devlore:*)\"\n    ]\n  },\n  \"x\": 1\n}\n"
        );
        assert_eq!(allow_devlore(Some(&out)).unwrap(), None);
    }

    #[test]
    fn settings_without_allow_or_permissions_get_them() {
        let out = allow_devlore(Some("{\n  \"hooks\": {}\n}\n"))
            .unwrap()
            .unwrap();
        assert_eq!(
            out,
            "{\n  \"hooks\": {},\n  \"permissions\": { \"allow\": [\"Bash(devlore:*)\"] }\n}\n"
        );
        let out = allow_devlore(Some("{\"permissions\": {\"deny\": []}}"))
            .unwrap()
            .unwrap();
        assert_eq!(
            out,
            "{\"permissions\": {\"allow\": [\"Bash(devlore:*)\"], \"deny\": []}}"
        );
        let out = allow_devlore(Some("{\"permissions\": {\"allow\": []}}"))
            .unwrap()
            .unwrap();
        assert_eq!(out, "{\"permissions\": {\"allow\": [\"Bash(devlore:*)\"]}}");
        let out = allow_devlore(Some("{}")).unwrap().unwrap();
        assert_eq!(
            out,
            "{\"permissions\": { \"allow\": [\"Bash(devlore:*)\"] }}"
        );
        assert!(allow_devlore(None).unwrap().is_some());
    }

    #[test]
    fn settings_of_the_wrong_shape_are_refused() {
        assert!(allow_devlore(Some("[]")).is_err());
        assert!(allow_devlore(Some("{\"permissions\": []}")).is_err());
        assert!(allow_devlore(Some("{\"permissions\": {\"allow\": {}}}")).is_err());
        assert!(allow_devlore(Some("{")).is_err());
    }

    #[test]
    fn gitignore_gets_one_line() {
        assert_eq!(gitignore_add(None, "a").as_deref(), Some("a\n"));
        assert_eq!(gitignore_add(Some("x"), "a").as_deref(), Some("x\na\n"));
        assert_eq!(gitignore_add(Some("x\n/a\n"), "a"), None);
    }

    #[test]
    fn version_ranges() {
        assert_eq!(version_satisfies("0.6.2", ">=0.6"), Ok(true));
        assert_eq!(version_satisfies("0.5.9", ">=0.6"), Ok(false));
        assert_eq!(version_satisfies("0.6.2", ">=0.4, <0.7"), Ok(true));
        assert_eq!(version_satisfies("0.7.0", ">=0.4, <0.7"), Ok(false));
        assert!(version_satisfies("0.6.2", "soon").is_err());
        assert!(version_satisfies("0.6.2", "^0.6").is_err());
        assert!(version_satisfies("0.6.2", "~0.6").is_err());
        assert_eq!(min_range("0.6.2"), ">=0.6");
    }
}
