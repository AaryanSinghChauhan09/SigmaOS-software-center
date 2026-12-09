//! Software-center catalog model.
//!
//! Inspired by PackageKit/gnome-software: aggregates application
//! metadata from freedesktop `.desktop` files and AppStream
//! component XML, exposes category browsing and search, and tracks
//! install state.
//!
//! `.desktop` parsing follows the Desktop Entry Specification;
//! AppStream parsing covers the component XML subset (metainfo)
//! without an XML dependency.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---------------- .desktop entries ----------------

/// A parsed `.desktop` file (Desktop Entry Specification subset).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DesktopEntry {
    /// Group sections seen, in order.
    pub groups: Vec<String>,
    /// `[Desktop Entry]` keys (unlocalized; `key[locale]` kept verbatim).
    pub keys: BTreeMap<String, String>,
}

impl DesktopEntry {
    /// Parse INI-style desktop entry text.
    pub fn parse(text: &str) -> Self {
        let mut e = Self::default();
        let mut group = String::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                group = line[1..line.len() - 1].to_string();
                e.groups.push(group.clone());
                continue;
            }
            if let Some(eq) = line.find('=') {
                let k = line[..eq].trim().to_string();
                let v = line[eq + 1..].trim().to_string();
                // keys are per-group; store as "Group/Key" to disambiguate
                let key = if group == "Desktop Entry" {
                    k
                } else {
                    format!("{group}/{k}")
                };
                e.keys.insert(key, v);
            }
        }
        e
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.keys.get(key).map(|s| s.as_str())
    }

    /// Display name (falls back through common locales).
    pub fn name(&self) -> String {
        self.get("Name")
            .or_else(|| self.get("Name[C]").or_else(|| self.get("Name[en]")))
            .unwrap_or("")
            .to_string()
    }

    /// One-line description.
    pub fn comment(&self) -> String {
        self.get("Comment").unwrap_or("").to_string()
    }

    /// Exec= command line.
    pub fn exec(&self) -> String {
        self.get("Exec").unwrap_or("").to_string()
    }

    /// Icon name/path.
    pub fn icon(&self) -> String {
        self.get("Icon").unwrap_or("").to_string()
    }

    /// Semicolon-separated categories.
    pub fn categories(&self) -> Vec<String> {
        self.get("Categories")
            .map(|c| {
                c.split(';')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the entry is hidden from menus.
    pub fn hidden(&self) -> bool {
        self.get("NoDisplay").map(|v| v == "true").unwrap_or(false)
            || self.get("Hidden").map(|v| v == "true").unwrap_or(false)
    }

    /// Whether the entry is a desktop application (Type=Application).
    pub fn is_application(&self) -> bool {
        self.get("Type")
            .map(|t| t == "Application")
            .unwrap_or(false)
    }
}

// ---------------- AppStream components ----------------

/// A parsed AppStream `<component>` (metainfo subset).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Component {
    /// `type` attribute (e.g. desktop-application).
    pub kind: String,
    /// Unique id (usually reverse-DNS or desktop-id).
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    /// `<categories><category>` values.
    pub categories: Vec<String>,
    /// `<launchable type="desktop-id">` values.
    pub launchables: Vec<String>,
    /// `<url type="homepage">` etc.
    pub urls: BTreeMap<String, String>,
    /// Project license SPDX id.
    pub license: String,
    /// `<developer><name>`.
    pub developer: String,
    /// `<provides><binary>` values.
    pub binaries: Vec<String>,
}

/// Minimal tolerant XML scanner for the AppStream metainfo subset.
/// Extracts elements by name with attributes; ignores namespaces.
fn parse_attrs(s: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    let mut rest = s;
    while let Some(i) = rest.find('=') {
        let key = rest[..i].trim().to_string();
        rest = &rest[i + 1..];
        let rest2 = rest.trim_start();
        let quote = rest2.chars().next().unwrap_or(' ');
        if quote != '"' && quote != '\'' {
            break;
        }
        let inner = &rest2[1..];
        if let Some(end) = inner.find(quote) {
            m.insert(key, inner[..end].to_string());
            rest = &inner[end + 1..];
        } else {
            break;
        }
    }
    m
}

/// Parse `<tag attr="v">text</tag>` occurrences; returns (elem, inner_range).
fn scan_elements(xml: &str, tag: &str) -> Vec<(BTreeMap<String, String>, String, usize)> {
    let mut out = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut pos = 0;
    while let Some(i) = xml[pos..].find(&open) {
        let abs = pos + i;
        // must be followed by space, '>' or '/'
        let after = &xml[abs + open.len()..];
        let ok = after.starts_with(' ') || after.starts_with('>') || after.starts_with('/');
        if !ok {
            pos = abs + open.len();
            continue;
        }
        // find '>' of open tag
        let Some(gt) = xml[abs..].find('>') else {
            break;
        };
        let gt_abs = abs + gt;
        let attrs = parse_attrs(&xml[abs + open.len()..gt_abs]);
        let self_close = xml[..gt_abs].trim_end().ends_with('/');
        if self_close {
            out.push((attrs, String::new(), abs));
            pos = gt_abs + 1;
            continue;
        }
        let Some(c) = xml[gt_abs + 1..].find(&close) else {
            break;
        };
        let inner_start = gt_abs + 1;
        let inner_end = inner_start + c;
        let text = xml[inner_start..inner_end].to_string();
        out.push((attrs, text, abs));
        pos = inner_end + close.len();
    }
    out
}

/// Strip all markup to get plain text (keeps text at any depth).
fn text_of(inner: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in inner.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse a metainfo XML document into a Component.
pub fn parse_component(xml: &str) -> Option<Component> {
    // find <component ...> ... </component>
    let comps = scan_elements(xml, "component");
    let (attrs, inner, _) = comps.first()?.clone();
    let mut c = Component {
        kind: attrs.get("type").cloned().unwrap_or_default(),
        ..Default::default()
    };
    // direct child elements of component
    for tag in [
        "id",
        "name",
        "summary",
        "description",
        "developer",
        "license",
    ] {
        if let Some((_, text, _)) = scan_elements(&inner, tag).first() {
            match tag {
                "id" => c.id = text_of(text),
                "name" => c.name = text_of(text),
                "summary" => c.summary = text_of(text),
                "description" => c.description = text_of(text),
                "license" => c.license = text_of(text),
                "developer" => {
                    // developer has <name> child
                    if let Some((_, n, _)) = scan_elements(text, "name").first() {
                        c.developer = text_of(n);
                    } else {
                        c.developer = text_of(text);
                    }
                }
                _ => {}
            }
        }
    }
    // categories
    for (ca, ctext, _) in scan_elements(&inner, "categories") {
        let _ = ca;
        for (_, cat_text, _) in scan_elements(&ctext, "category") {
            let v = text_of(&cat_text);
            if !v.is_empty() {
                c.categories.push(v);
            }
        }
    }
    // launchables
    for (la, ltext, _) in scan_elements(&inner, "launchable") {
        if la.get("type").map(|t| t == "desktop-id").unwrap_or(false) {
            let v = text_of(&ltext);
            if !v.is_empty() {
                c.launchables.push(v);
            }
        }
    }
    // urls
    for (ua, utext, _) in scan_elements(&inner, "url") {
        if let Some(t) = ua.get("type") {
            c.urls.insert(t.clone(), text_of(&utext));
        }
    }
    // provides/binary
    for (_, ptext, _) in scan_elements(&inner, "provides") {
        for (_, btext, _) in scan_elements(&ptext, "binary") {
            let v = text_of(&btext);
            if !v.is_empty() {
                c.binaries.push(v);
            }
        }
    }
    if c.id.is_empty() && c.name.is_empty() {
        return None;
    }
    Some(c)
}

// ---------------- catalog ----------------

/// Unified catalog entry shown to the user.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub icon: String,
    pub categories: Vec<String>,
    /// Package name if known (AppStream <id> or pkgname).
    pub package: Option<String>,
    pub installed: bool,
    /// Source: desktop-id or component id.
    pub desktop_id: Option<String>,
}

/// The software catalog.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub entries: Vec<CatalogEntry>,
}

/// Freedesktop main menu categories (Menu spec "Registered Categories").
pub const MAIN_CATEGORIES: &[&str] = &[
    "AudioVideo",
    "Development",
    "Education",
    "Game",
    "Graphics",
    "Network",
    "Office",
    "Science",
    "Settings",
    "System",
    "Utility",
];

impl Catalog {
    /// Build catalog from .desktop dir + AppStream metainfo dir.
    /// `installed_pkgs` = set of installed package names (dpkg status Names).
    pub fn load(
        desktop_dir: &Path,
        appstream_dir: &Path,
        installed_pkgs: &std::collections::BTreeSet<String>,
    ) -> std::io::Result<Self> {
        let mut entries = Vec::new();
        // desktop entries
        if let Ok(rd) = std::fs::read_dir(desktop_dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&p) else {
                    continue;
                };
                let de = DesktopEntry::parse(&text);
                if !de.is_application() || de.hidden() {
                    continue;
                }
                let id = p
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                entries.push(CatalogEntry {
                    id: id.clone(),
                    name: de.name(),
                    summary: de.comment(),
                    icon: de.icon(),
                    categories: de.categories(),
                    package: None,
                    installed: false,
                    desktop_id: Some(id),
                });
            }
        }
        // appstream components — enrich or add
        let mut xmls = Vec::new();
        collect_xml(appstream_dir, &mut xmls);
        for path in xmls {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some(comp) = parse_component(&text) else {
                continue;
            };
            if !comp.kind.contains("application") && comp.launchables.is_empty() {
                continue;
            }
            // match existing desktop entry by launchable desktop-id
            let desktop_id = comp.launchables.first().cloned();
            let installed = installed_pkgs.contains(&comp.id);
            if let Some(e) = entries.iter_mut().find(|e| {
                desktop_id.as_ref().is_some_and(|d| {
                    e.desktop_id
                        .as_ref()
                        .is_some_and(|eid| d == eid || d == &format!("{eid}.desktop"))
                })
            }) {
                if !comp.summary.is_empty() {
                    e.summary = comp.summary.clone();
                }
                if e.name.is_empty() {
                    e.name = comp.name.clone();
                }
                if !comp.categories.is_empty() {
                    e.categories = comp.categories.clone();
                }
                if !comp.id.is_empty() {
                    e.package = Some(comp.id.clone());
                }
                e.installed = e.installed || installed;
            } else {
                entries.push(CatalogEntry {
                    id: comp.id.clone(),
                    name: comp.name.clone(),
                    summary: comp.summary.clone(),
                    icon: String::new(),
                    categories: comp.categories.clone(),
                    package: Some(comp.id),
                    installed,
                    desktop_id,
                });
            }
        }
        entries.sort_by_key(|a| a.name.to_lowercase());
        Ok(Self { entries })
    }

    /// Case-insensitive substring search over name+summary+id.
    pub fn search(&self, query: &str) -> Vec<&CatalogEntry> {
        let q = query.to_lowercase();
        self.entries
            .iter()
            .filter(|e| {
                e.name.to_lowercase().contains(&q)
                    || e.summary.to_lowercase().contains(&q)
                    || e.id.to_lowercase().contains(&q)
            })
            .collect()
    }

    /// Entries in a given (main or extra) category.
    pub fn by_category(&self, cat: &str) -> Vec<&CatalogEntry> {
        self.entries
            .iter()
            .filter(|e| e.categories.iter().any(|c| c == cat))
            .collect()
    }

    /// Installed entries only.
    pub fn installed(&self) -> Vec<&CatalogEntry> {
        self.entries.iter().filter(|e| e.installed).collect()
    }

    /// Upgradable = installed but package has newer candidate — modelled
    /// as a flag set by caller; here we just expose installed list.
    pub fn count_by_category(&self) -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for e in &self.entries {
            for c in &e.categories {
                *m.entry(c.clone()).or_insert(0) += 1;
            }
        }
        m
    }
}

fn collect_xml(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                collect_xml(&p, out);
            } else if matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("xml") | Some("metainfo.xml")
            ) {
                out.push(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESKTOP: &str = "\
[Desktop Entry]
Type=Application
Name=Text Editor
Comment=Edit text files
Exec=editor %F
Icon=accessories-text-editor
Categories=Utility;TextEditor;
";

    const APPSTREAM: &str = "\
<?xml version=\"1.0\"?>
<components>
  <component type=\"desktop-application\">
    <id>org.example.editor</id>
    <name>Text Editor</name>
    <summary>A fine editor</summary>
    <description><p>Long description here.</p></description>
    <launchable type=\"desktop-id\">editor.desktop</launchable>
    <categories><category>Utility</category></categories>
    <developer><name>Example Corp</name></developer>
    <provides><binary>editor</binary></provides>
    <url type=\"homepage\">https://example.com</url>
  </component>
</components>
";

    #[test]
    fn parses_desktop_entry() {
        let e = DesktopEntry::parse(DESKTOP);
        assert!(e.is_application());
        assert_eq!(e.name(), "Text Editor");
        assert_eq!(e.exec(), "editor %F");
        assert_eq!(
            e.categories(),
            vec!["Utility".to_string(), "TextEditor".to_string()]
        );
        assert!(!e.hidden());
    }

    #[test]
    fn parses_appstream_component() {
        let c = parse_component(APPSTREAM).unwrap();
        assert_eq!(c.kind, "desktop-application");
        assert_eq!(c.id, "org.example.editor");
        assert_eq!(c.name, "Text Editor");
        assert_eq!(c.summary, "A fine editor");
        assert_eq!(c.description, "Long description here.");
        assert_eq!(c.launchables, vec!["editor.desktop".to_string()]);
        assert_eq!(c.categories, vec!["Utility".to_string()]);
        assert_eq!(c.developer, "Example Corp");
        assert_eq!(c.binaries, vec!["editor".to_string()]);
        assert_eq!(
            c.urls.get("homepage").map(|s| s.as_str()),
            Some("https://example.com")
        );
    }

    #[test]
    fn catalog_search_and_categories() {
        let tmp = std::env::temp_dir().join(format!("sc-{}", std::process::id()));
        let dd = tmp.join("applications");
        let ad = tmp.join("metainfo");
        std::fs::create_dir_all(&dd).unwrap();
        std::fs::create_dir_all(&ad).unwrap();
        std::fs::write(dd.join("editor.desktop"), DESKTOP).unwrap();
        std::fs::write(ad.join("org.example.editor.metainfo.xml"), APPSTREAM).unwrap();

        let mut installed = std::collections::BTreeSet::new();
        installed.insert("org.example.editor".to_string());
        let cat = Catalog::load(&dd, &ad, &installed).unwrap();
        // desktop entry enriched by appstream component
        assert_eq!(cat.entries.len(), 1);
        let e = &cat.entries[0];
        assert_eq!(e.name, "Text Editor");
        assert!(e.installed);
        assert_eq!(e.package.as_deref(), Some("org.example.editor"));
        assert_eq!(cat.search("editor").len(), 1);
        assert_eq!(cat.by_category("Utility").len(), 1);
        assert_eq!(cat.installed().len(), 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hidden_and_nonapps_excluded() {
        let e = DesktopEntry::parse("[Desktop Entry]\nType=Application\nName=X\nNoDisplay=true\n");
        assert!(e.hidden());
        let link = DesktopEntry::parse("[Desktop Entry]\nType=Link\nName=Y\nURL=https://x\n");
        assert!(!link.is_application());
    }
}
