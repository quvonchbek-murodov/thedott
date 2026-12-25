use std::collections::HashMap;

use super::TEXT_LENGTH;
use crate::services::plain_text::one_line;
use crate::services::shell_integration::quoted;

pub(super) const IMAGE: &str = "{{.ID}}\t{{.Repository}}\t{{.Tag}}\t{{.Size}}";
/// Podman can’t show the size of a volume in a form of its own, so there it only has a name.
pub(super) const SCRIPT: &str = r#"
"$tool" system df --format '{{.Type}}	{{.Size}}	{{.Reclaimable}}' || return 1
printf '\002\n'
"$tool" system df -v --format '{{range .Volumes}}{{.Name}}	{{.Size}}{{println}}{{end}}' 2>/dev/null ||
  "$tool" volume ls --format '{{.Name}}' 2>/dev/null
return 0"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub id: String,
    /// `None` for what is left over from a build or an older version.
    pub name: Option<String>,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Images,
    Containers,
    Volumes,
    BuildCache,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Images => "Images",
            Self::Containers => "Containers",
            Self::Volumes => "Volumes",
            Self::BuildCache => "Build cache",
        }
    }

    /// Deletes what isn’t used. There is none for volumes, because what is in them can’t be fetched again.
    pub fn clean_command(self, tool: &str) -> Option<String> {
        match self {
            Self::Images => Some(format!("{tool} image prune -a")),
            Self::Containers => Some(format!("{tool} container prune")),
            Self::BuildCache => Some(format!("{tool} builder prune")),
            Self::Volumes => None,
        }
    }
}

/// How much space something takes up, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub kind: Kind,
    pub size: u64,
    /// How much of it isn’t used.
    pub unused: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub name: String,
    pub size: Option<u64>,
}

impl Volume {
    /// Packs what is inside into the folder of the shell. A container does it, because only those reach a volume.
    pub fn backup_command(&self, tool: &str) -> String {
        let volume = quoted(&format!("{}:/volume:ro", self.name));
        let file = quoted(&format!("/backup/{}.tar.gz", self.name));
        let image = "docker.io/library/alpine";
        format!("{tool} run --rm -v {volume} -v \"$PWD\":/backup {image} tar czf {file} -C /volume .")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Storage {
    pub spaces: Vec<Space>,
    /// The biggest first.
    pub volumes: Vec<Volume>,
}

/// The biggest first.
pub(super) fn images(output: &str) -> Vec<Image> {
    let mut images: Vec<_> = output.lines().filter_map(image).collect();
    images.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    images
}

fn image(line: &str) -> Option<Image> {
    let mut fields = line.split('\t').map(|field| one_line(field, TEXT_LENGTH));
    let (id, repository, tag, size) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
    let name = match (repository.as_str(), tag.as_str()) {
        ("<none>" | "", _) => None,
        (_, "<none>" | "") => Some(repository),
        _ => Some(format!("{repository}:{tag}")),
    };
    Some(Image { id, name, size: bytes(&size)? })
}

pub(super) fn storage(output: &str) -> Storage {
    let (spaces, volumes) = output.split_once("\u{2}\n").unwrap_or((output, ""));
    let spaces = spaces.lines().filter_map(|line| {
        let mut fields = line.split('\t');
        let kind = match fields.next()? {
            "Images" => Kind::Images,
            "Containers" => Kind::Containers,
            "Local Volumes" => Kind::Volumes,
            "Build Cache" => Kind::BuildCache,
            _ => return None,
        };
        // Such as `1.2GB (40%)`.
        let mut amounts = fields.map(|field| bytes(field.split('(').next()?));
        Some(Space { kind, size: amounts.next()??, unused: amounts.next()?? })
    });
    let volumes = volumes.lines().filter(|line| !line.is_empty()).map(|line| {
        let (name, size) = line.split_once('\t').unwrap_or((line, ""));
        (one_line(name, TEXT_LENGTH), bytes(size))
    });
    // One name can be there twice if it changes while it is listed.
    let volumes: HashMap<_, _> = volumes.collect();
    let mut volumes: Vec<_> = volumes.into_iter().map(|(name, size)| Volume { name, size }).collect();
    volumes.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    Storage { spaces: spaces.collect(), volumes }
}

/// Reads an amount such as `1.35GB`, `12.5MiB` or `0B`.
pub(super) fn bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let unit = text.find(|c: char| c.is_ascii_alphabetic())?;
    let (number, unit) = (text[..unit].trim(), &text[unit..]);
    let size = match unit {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = number.parse::<f64>().ok()? * size;
    (bytes.is_finite() && bytes >= 0.0).then_some(bytes as u64)
}
