//! Single-pass placeholder expansion for titles, tooltips and `run` arguments.
//!
//! Values inserted for a placeholder are never scanned again, so a selected
//! file whose name contains `{name}` or `{path}` cannot inject another
//! placeholder into the result.

use crate::config::Invocation;
use std::path::Path;

fn display(path: &Path) -> String {
    format!("{}", path.display())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|value| format!("{}", Path::new(value).display()))
        .unwrap_or_else(|| display(path))
}

fn parent(path: &Path) -> String {
    path.parent().map(display).unwrap_or_default()
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|value| format!("{}", Path::new(value).display()))
        .unwrap_or_default()
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|value| format!("{}", Path::new(value).display()))
        .unwrap_or_default()
}

fn value_for(token: &str, invocation: &Invocation) -> Option<String> {
    let selected = invocation.selected.first();
    let base = invocation
        .base_dir
        .clone()
        .or_else(|| selected.cloned())
        .unwrap_or_default();
    let path = selected.unwrap_or(&base);

    Some(match token {
        "path" => display(&base),
        "name" => file_name(&base),
        "parent" => parent(&base),
        "file" => selected.map(|value| display(value)).unwrap_or_default(),
        "fileName" => selected.map(|value| file_name(value)).unwrap_or_default(),
        "stem" => file_stem(path),
        "extension" | "ext" => extension(path),
        "count" => format!("{}", invocation.selected.len()),
        "files" => invocation
            .selected
            .iter()
            .map(|value| display(value))
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    })
}

/// Replaces known `{name}` placeholders in one pass. Unknown placeholders are
/// left untouched so a literal brace in a command line keeps working.
pub fn render(template: &str, invocation: &Invocation) -> String {
    if !template.contains('{') {
        return template.to_owned();
    }

    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let token = &after[..end];
        match value_for(token, invocation) {
            Some(value) => output.push_str(&value),
            None => {
                output.push('{');
                output.push_str(token);
                output.push('}');
            }
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::render;
    use crate::config::{Invocation, Scope};
    use std::path::PathBuf;

    fn invocation(selected: Vec<PathBuf>) -> Invocation {
        Invocation {
            scope: Scope::Multiple,
            base_dir: Some(PathBuf::from(r"D:\work")),
            selected,
        }
    }

    #[test]
    fn expands_all_supported_placeholders() {
        let invocation = invocation(vec![PathBuf::from(r"D:\work\a b.tar.gz")]);
        assert_eq!(
            render(
                "{path}|{name}|{parent}|{file}|{fileName}|{stem}|{extension}|{count}",
                &invocation
            ),
            r"D:\work|work|D:\|D:\work\a b.tar.gz|a b.tar.gz|a b.tar|gz|1"
        );
    }

    #[test]
    fn expands_file_list_for_arguments() {
        let invocation = invocation(vec![
            PathBuf::from(r"D:\work\a.txt"),
            PathBuf::from(r"D:\work\b.txt"),
        ]);
        assert_eq!(
            render("{files}", &invocation),
            r"D:\work\a.txt D:\work\b.txt"
        );
    }

    #[test]
    fn inserted_values_are_not_expanded_again() {
        let invocation = invocation(vec![PathBuf::from(r"D:\work\{name}.txt")]);
        assert_eq!(render("{fileName}", &invocation), r"{name}.txt");
        assert_eq!(render("x{file}y", &invocation), r"xD:\work\{name}.txty");
    }

    #[test]
    fn leaves_unknown_placeholders_untouched() {
        let invocation = invocation(Vec::new());
        assert_eq!(
            render("{unknown} {unclosed", &invocation),
            "{unknown} {unclosed"
        );
    }
}
