use std::collections::HashMap;
use std::fs;
use std::path::Path;

use tracing::error;

use super::function_library::FunctionTagEntry;

pub fn load_test_functions<S: std::hash::BuildHasher>(
    functions: &mut HashMap<String, String, S>,
) -> usize {
    let before = functions.len();
    for &id in pumpkin_data::test_function::all_test_function_names() {
        if let Some(content) = pumpkin_data::test_function::get_test_function_source(id) {
            functions.insert(id.to_owned(), content.to_owned());
        }
    }
    functions.len() - before
}

pub fn load_functions_from_dir<S: std::hash::BuildHasher>(
    namespace: &str,
    function_dir: &Path,
    functions: &mut HashMap<String, String, S>,
) {
    if !function_dir.is_dir() {
        return;
    }
    load_functions_recursive(namespace, function_dir, function_dir, functions);
}

fn load_functions_recursive<S: std::hash::BuildHasher>(
    namespace: &str,
    base_dir: &Path,
    current_dir: &Path,
    functions: &mut HashMap<String, String, S>,
) {
    let Ok(entries) = fs::read_dir(current_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if super::is_subfolder(&entry) {
            load_functions_recursive(namespace, base_dir, &path, functions);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mcfunction"))
            && let Ok(rel_path) = path.strip_prefix(base_dir)
        {
            let mut stem_path = rel_path.to_string_lossy().to_string();
            if let Some(s) = stem_path.strip_suffix(".mcfunction") {
                stem_path = s.to_string();
            }
            // Convert Windows backslashes to forward slashes if any
            let stem_path = stem_path.replace('\\', "/");
            let function_id = format!("{namespace}:{stem_path}");
            if let Ok(content) = fs::read_to_string(&path) {
                functions.insert(function_id, content);
            }
        }
    }
}

pub fn load_function_tags_from_dir<S: std::hash::BuildHasher>(
    namespace: &str,
    tags_dir: &Path,
    function_tags: &mut HashMap<String, Vec<FunctionTagEntry>, S>,
) {
    let function_tags_dir = tags_dir.join("function");
    let function_tags_dir_plural = tags_dir.join("functions");
    for dir in [&function_tags_dir, &function_tags_dir_plural] {
        if dir.is_dir() {
            load_tags_recursive(namespace, dir, dir, function_tags);
        }
    }
}

fn load_tags_recursive<S: std::hash::BuildHasher>(
    namespace: &str,
    base_dir: &Path,
    current_dir: &Path,
    tags: &mut HashMap<String, Vec<FunctionTagEntry>, S>,
) {
    let Ok(entries) = fs::read_dir(current_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if super::is_subfolder(&entry) {
            load_tags_recursive(namespace, base_dir, &path, tags);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            && let Ok(rel_path) = path.strip_prefix(base_dir)
        {
            let mut stem_path = rel_path.to_string_lossy().to_string();
            if let Some(s) = stem_path.strip_suffix(".json") {
                stem_path = s.to_string();
            }
            let stem_path = stem_path.replace('\\', "/");
            let tag_id = format!("{namespace}:{stem_path}");
            let parsed = super::read_json_file(&path)
                .map_err(|error| error.to_string())
                .and_then(|content| serde_json::from_str(&content).map_err(|e| e.to_string()))
                .and_then(|json| parse_tag_file(&json).ok_or_else(|| "Invalid tag".to_owned()));
            match parsed {
                Ok((replace, entries)) => {
                    let tag = tags.entry(tag_id).or_default();
                    if replace {
                        tag.clear();
                    }
                    tag.extend(entries);
                }
                Err(error) => error!("Couldn't read tag list {tag_id} from {path:?}: {error}"),
            }
        }
    }
}

/// Whether the file replaces the entries of other data packs, and its own entries.
fn parse_tag_file(json: &serde_json::Value) -> Option<(bool, Vec<FunctionTagEntry>)> {
    let replace = json.get("replace").and_then(serde_json::Value::as_bool);
    let entries = json.get("values")?.as_array()?.iter().map(|value| {
        let (id, required) = match value.as_str() {
            Some(id) => (id, true),
            None => (
                value.get("id")?.as_str()?,
                value
                    .get("required")
                    .map_or(Some(true), serde_json::Value::as_bool)?,
            ),
        };
        let (is_tag, id) = id.strip_prefix('#').map_or((false, id), |id| (true, id));
        let id = if id.contains(':') {
            id.to_owned()
        } else {
            format!("minecraft:{id}")
        };
        Some(FunctionTagEntry {
            id,
            is_tag,
            required,
        })
    });
    Some((replace.unwrap_or(false), entries.collect::<Option<_>>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 3392: a link to a folder above it made the loaders recurse until the stack ended.
    #[test]
    fn a_link_to_a_folder_above_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let pack = root.path().join("pack");
        let functions_dir = pack.join("function");
        fs::create_dir_all(functions_dir.join("inner")).unwrap();
        fs::write(functions_dir.join("inner/a.mcfunction"), "say a").unwrap();
        link_folder(&functions_dir, &functions_dir.join("inner/loop"));
        let linked_pack = root.path().join("linked");
        link_folder(&pack, &linked_pack);

        for pack in [&pack, &linked_pack] {
            let dir = pack.join("function");
            let mut functions = HashMap::new();
            load_functions_recursive("test", &dir, &dir, &mut functions);
            assert_eq!(
                functions,
                HashMap::from([("test:inner/a".to_owned(), "say a".to_owned())])
            );
        }
    }

    #[cfg(unix)]
    fn link_folder(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A junction, which needs no rights that a symbolic link needs.
    #[cfg(windows)]
    fn link_folder(target: &Path, link: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link.to_string_lossy().replace('/', "\\"))
            .arg(target.to_string_lossy().replace('/', "\\"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn tag_files_have_optional_entries_and_references() {
        let json = serde_json::json!({
            "replace": true,
            "values": ["a:b", "#c", {"id": "#d:e", "required": false}]
        });
        let entry = |id: &str, is_tag, required| FunctionTagEntry {
            id: id.to_owned(),
            is_tag,
            required,
        };
        assert_eq!(
            parse_tag_file(&json),
            Some((
                true,
                vec![
                    entry("a:b", false, true),
                    entry("minecraft:c", true, true),
                    entry("d:e", true, false)
                ]
            ))
        );
        assert_eq!(parse_tag_file(&serde_json::json!({"values": [1]})), None);
    }
}
