//! Reconcile native Jellyfin virtual folders before the server opens its database.
use std::{env, error::Error, fs, io::Write, path::Path};
use xmltree::{Element, XMLNode};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn field(name: &str, value: &str) -> Element {
    let mut element = Element::new(name);
    element.children.push(XMLNode::Text(value.into()));
    element
}

fn options(path: &Path, location: &str) -> Result<()> {
    let mut xml = match fs::File::open(path) {
        Ok(file) => Element::parse(file)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Element::new("LibraryOptions"),
        Err(e) => return Err(e.into()),
    };
    if xml.name != "LibraryOptions" {
        return Err(format!("Unexpected library settings in {}", path.display()).into());
    }
    let original = xml.clone();
    let mut paths = Element::new("PathInfos");
    let mut info = Element::new("MediaPathInfo");
    info.children
        .push(XMLNode::Element(field("Path", location)));
    paths.children.push(XMLNode::Element(info));
    // Preserve metadata languages, provider order and other operator preferences.
    for setting in [
        paths,
        field("Enabled", "true"),
        field("EnableRealtimeMonitor", "false"),
        field("SaveLocalMetadata", "false"),
        field("SaveSubtitlesWithMedia", "false"),
        field("SaveLyricsWithMedia", "false"),
        field("SaveTrickplayWithMedia", "false"),
        Element::new("MetadataSavers"),
    ] {
        xml.children
            .retain(|n| n.as_element().is_none_or(|e| e.name != setting.name));
        xml.children.push(XMLNode::Element(setting));
    }
    if xml != original {
        let mut bytes = Vec::new();
        xml.write(&mut bytes)?;
        let next = path.with_extension("xml.next");
        let mut file = fs::File::create(&next)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(next, path)?;
    }
    Ok(())
}

fn reconcile(root: &Path, name: &str, collection: &str, location: &str) -> Result<()> {
    let dir = root.join(name);
    let marker = format!("{collection}.collection");
    let mut linked = false;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let folder = entry.path();
        if entry.file_type()?.is_symlink() {
            return Err(format!("Unexpected library symlink {}", folder.display()).into());
        }
        if !folder.is_dir() {
            continue;
        }
        for item in fs::read_dir(&folder)? {
            let path = item?.path();
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if ext.eq_ignore_ascii_case("mblink") {
                let target = fs::read_to_string(&path)?;
                let matches = target.trim_end_matches('/') == location;
                if folder == dir {
                    if !matches || linked {
                        return Err(format!("Conflicting media paths in {}", dir.display()).into());
                    }
                    linked = true;
                } else if matches {
                    return Err(
                        format!("{location} already belongs to {}", folder.display()).into(),
                    );
                }
            } else if folder == dir
                && ext.eq_ignore_ascii_case("collection")
                && path.file_name().unwrap() != marker.as_str()
            {
                return Err(format!("Conflicting collection type in {}", dir.display()).into());
            }
        }
    }
    fs::create_dir_all(&dir)?;
    options(&dir.join("options.xml"), location)?;
    let marker = dir.join(marker);
    if !marker.try_exists()? {
        fs::File::create_new(marker)?;
    }
    if !linked {
        // Jellyfin reads the entire file as a path, including any trailing newline.
        let next = dir.join("library.mblink.next");
        fs::write(&next, location)?;
        fs::rename(
            next,
            dir.join(Path::new(location).file_name().unwrap())
                .with_extension("mblink"),
        )?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [data, name, collection, location] = args.as_slice() else {
        return Err("expected DATA NAME COLLECTION LOCATION".into());
    };
    let root = Path::new(data).join("root/default");
    fs::create_dir_all(&root)?;
    reconcile(&root, name, collection, location)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_preferences_and_reject_conflicts() -> Result<()> {
        let root = env::temp_dir().join(format!("jellyfin-libraries-{}", std::process::id()));
        fs::create_dir(&root)?;
        let movies = || reconcile(&root, "Movies", "movies", "/data/movies");
        movies()?;
        let folder = root.join("Movies");
        let path = folder.join("options.xml");
        let link = folder.join("movies.mblink");
        assert_eq!(fs::read_to_string(&link)?, "/data/movies");
        assert!(folder.join("movies.collection").is_file());
        fs::write(&path,"<LibraryOptions><PreferredMetadataLanguage>de</PreferredMetadataLanguage><SaveSubtitlesWithMedia>true</SaveSubtitlesWithMedia></LibraryOptions>")?;
        movies()?;
        let merged = fs::read_to_string(&path)?;
        assert!(merged.contains("<PreferredMetadataLanguage>de</PreferredMetadataLanguage>"));
        assert!(merged.contains("<SaveSubtitlesWithMedia>false</SaveSubtitlesWithMedia>"));
        assert!(merged.contains("<Path>/data/movies</Path>"));
        movies()?;
        assert_eq!(merged, fs::read_to_string(&path)?);
        assert!(reconcile(&root, "Other", "movies", "/data/movies").is_err());
        assert!(reconcile(&root, "Movies", "tvshows", "/data/movies").is_err());
        fs::write(&link, "/somewhere/else")?;
        assert!(movies().is_err());
        assert_eq!(fs::read_to_string(&link)?, "/somewhere/else");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
