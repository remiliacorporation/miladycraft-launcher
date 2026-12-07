use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// Parsed Maven coordinate: `group:artifact:version[:classifier][@extension]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MavenCoord {
    pub group: String,
    pub artifact: String,
    pub version: String,
    pub classifier: Option<String>,
    pub extension: String,
}

impl MavenCoord {
    /// Parses `group:artifact:version[:classifier][@ext]`, stripping optional `[...]` brackets.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let inner = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed);
        let (coord_part, ext) = match inner.rsplit_once('@') {
            Some((left, right)) if !right.is_empty() => (left, right.to_owned()),
            Some(_) => bail!("empty extension in Maven coordinate '{raw}'"),
            None => (inner, "jar".to_owned()),
        };
        let parts: Vec<&str> = coord_part.split(':').collect();
        if parts.len() < 3 || parts.len() > 4 {
            bail!("invalid Maven coordinate '{raw}'");
        }
        if parts[0].is_empty() || parts[1].is_empty() || parts[2].is_empty() {
            bail!("empty component in Maven coordinate '{raw}'");
        }
        let classifier = parts
            .get(3)
            .copied()
            .filter(|c| !c.is_empty())
            .map(ToOwned::to_owned);
        Ok(Self {
            group: parts[0].to_owned(),
            artifact: parts[1].to_owned(),
            version: parts[2].to_owned(),
            classifier,
            extension: ext,
        })
    }

    /// Relative path under `libraries/` using `/` separators.
    pub fn relative_path(&self) -> String {
        let group_path = self.group.replace('.', "/");
        match &self.classifier {
            Some(classifier) => format!(
                "{group_path}/{}/{}/{}-{}-{}.{}",
                self.artifact,
                self.version,
                self.artifact,
                self.version,
                classifier,
                self.extension
            ),
            None => format!(
                "{group_path}/{}/{}/{}-{}.{}",
                self.artifact, self.version, self.artifact, self.version, self.extension
            ),
        }
    }

    /// Deduplication key across parent/child profiles: `group:artifact[:classifier]`.
    pub fn dedup_key(&self) -> String {
        match &self.classifier {
            Some(classifier) => format!("{}:{}:{classifier}", self.group, self.artifact),
            None => format!("{}:{}", self.group, self.artifact),
        }
    }

    /// Resolves a download URL against a Maven repository root URL.
    pub fn repo_url(&self, base_url: &str) -> String {
        let trimmed = base_url.trim_end_matches('/');
        format!("{trimmed}/{}", self.relative_path())
    }
}

#[cfg(test)]
mod tests {
    use super::MavenCoord;

    #[test]
    fn parses_standard_classifier_and_extension_coords() {
        let c1 = MavenCoord::parse("net.neoforged:neoforge:21.1.264:universal").unwrap();
        assert_eq!(
            c1.relative_path(),
            "net/neoforged/neoforge/21.1.264/neoforge-21.1.264-universal.jar"
        );
        assert_eq!(c1.dedup_key(), "net.neoforged:neoforge:universal");

        let c2 = MavenCoord::parse("[net.neoforged:neoform:1.21.1-20240808.144430:mappings@txt]")
            .unwrap();
        assert_eq!(
            c2.relative_path(),
            "net/neoforged/neoform/1.21.1-20240808.144430/neoform-1.21.1-20240808.144430-mappings.txt"
        );
        assert_eq!(c2.extension, "txt");

        let c3 = MavenCoord::parse("[net.neoforged:neoform:1.21.1-20240808.144430@zip]").unwrap();
        assert_eq!(
            c3.relative_path(),
            "net/neoforged/neoform/1.21.1-20240808.144430/neoform-1.21.1-20240808.144430.zip"
        );
        assert!(c3.classifier.is_none());
    }
}
