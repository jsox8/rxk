use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub type InstancePath = Vec<String>;
pub type Digest = String;

pub const MAX_SOURCE_CHARS: usize = 199_999;
pub const MAX_NAME_CHARS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Class {
    Folder,
    ModuleScript,
    Script,
    LocalScript,
    #[serde(rename = "Script:Client")]
    ClientScript,
    #[serde(rename = "Script:Server")]
    ServerScript,
    #[serde(rename = "Script:Plugin")]
    PluginScript,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Folder => "Folder",
            Class::ModuleScript => "ModuleScript",
            Class::Script => "Script",
            Class::LocalScript => "LocalScript",
            Class::ClientScript => "Script:Client",
            Class::ServerScript => "Script:Server",
            Class::PluginScript => "Script:Plugin",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    #[serde(rename = "c")]
    pub class: Class,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Digest>,
}

impl Node {
    pub fn folder() -> Self {
        Node {
            class: Class::Folder,
            digest: None,
        }
    }

    pub fn script(class: Class, digest: Digest) -> Self {
        Node {
            class,
            digest: Some(digest),
        }
    }

    pub fn module(digest: Digest) -> Self {
        Node::script(Class::ModuleScript, digest)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<Entry>", into = "Vec<Entry>")]
pub struct Manifest(pub BTreeMap<InstancePath, Node>);

pub type Versions = BTreeMap<InstancePath, Vec<Node>>;

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(rename = "p")]
    path: InstancePath,
    #[serde(flatten)]
    node: Node,
}

impl From<Vec<Entry>> for Manifest {
    fn from(entries: Vec<Entry>) -> Self {
        Manifest(entries.into_iter().map(|e| (e.path, e.node)).collect())
    }
}

impl From<Manifest> for Vec<Entry> {
    fn from(manifest: Manifest) -> Self {
        manifest
            .0
            .into_iter()
            .map(|(path, node)| Entry { path, node })
            .collect()
    }
}

impl Manifest {
    pub fn digest(&self) -> Digest {
        let bytes = serde_json::to_vec(self).expect("manifest serialises");
        digest(&bytes)
    }
}

pub fn digest(bytes: &[u8]) -> Digest {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn display_path(path: &[String]) -> String {
    path.join(".")
}

pub fn canonical_source(bytes: Vec<u8>) -> Result<String, String> {
    clean_text(bytes).and_then(within_limit)
}

pub fn clean_text(bytes: Vec<u8>) -> Result<String, String> {
    let text = String::from_utf8(bytes).map_err(|_| "source is not valid UTF-8".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.contains('\0') {
        return Err("source contains a NUL character".into());
    }
    Ok(if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.to_string()
    })
}

pub fn within_limit(text: String) -> Result<String, String> {
    if text.chars().count() > MAX_SOURCE_CHARS {
        return Err(format!(
            "source is longer than Studio's limit of {MAX_SOURCE_CHARS} characters"
        ));
    }
    Ok(text)
}

pub fn topmost<'a>(paths: impl IntoIterator<Item = &'a InstancePath>) -> Vec<InstancePath> {
    let sorted: BTreeSet<&InstancePath> = paths.into_iter().collect();
    let mut tops: Vec<InstancePath> = Vec::new();
    for path in sorted {
        if !tops.last().is_some_and(|top| path.starts_with(top)) {
            tops.push(path.clone());
        }
    }
    tops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_source_normalises_line_endings_and_bom() {
        let source = canonical_source(b"\xef\xbb\xbfa\r\nb\rc\n".to_vec()).unwrap();
        assert_eq!(source, "a\nb\nc\n");
        assert!(canonical_source(vec![0xff, 0xfe]).is_err());
        assert!(canonical_source(b"a\0b".to_vec()).is_err());
        assert!(canonical_source(vec![b'x'; MAX_SOURCE_CHARS + 1]).is_err());
    }

    #[test]
    fn digest_matches_the_published_blake3_vector() {
        assert_eq!(
            digest(b"abc"),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
    }

    #[test]
    fn manifest_round_trips_names_containing_separators() {
        let mut manifest = Manifest::default();
        manifest
            .0
            .insert(vec!["A".into(), "b.c/d".into()], Node::folder());
        let json = serde_json::to_string(&manifest).unwrap();
        assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), manifest);
    }
}
