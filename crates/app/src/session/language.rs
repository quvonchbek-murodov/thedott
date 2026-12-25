/// The name the highlighter knows a file's language by, and the name shown to the user.
pub fn detect(path: &str, text: &str) -> (&'static str, &'static str) {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    match name.as_str() {
        "makefile" | "gnumakefile" => return ("make", "Makefile"),
        "gemfile" | "rakefile" => return ("ruby", "Ruby"),
        ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zshenv" | ".zprofile" => return ("bash", "Shell"),
        "cargo.lock" => return ("toml", "TOML"),
        _ => {}
    }
    let is_plain_config = name.starts_with(".env") || path.contains("/nginx/") || name == "nginx.conf";
    if name.starts_with("dockerfile") || name.ends_with(".dockerfile") {
        return ("bash", "Dockerfile");
    }
    if is_plain_config {
        return ("bash", "Config");
    }
    match name.rsplit_once('.').map(|(_, extension)| extension).unwrap_or_default() {
        "swift" => ("swift", "Swift"),
        "go" => ("go", "Go"),
        "rs" => ("rust", "Rust"),
        "py" | "pyi" => ("python", "Python"),
        "js" | "jsx" | "mjs" | "cjs" => ("javascript", "JavaScript"),
        "ts" | "mts" | "cts" => ("typescript", "TypeScript"),
        "tsx" => ("tsx", "TypeScript"),
        "svelte" => ("svelte", "Svelte"),
        "vue" | "html" | "htm" | "xml" | "svg" | "plist" | "xhtml" => ("html", "HTML"),
        "c" | "h" | "m" => ("c", "C"),
        "cc" | "cpp" | "hpp" | "cxx" | "mm" => ("cpp", "C++"),
        "cs" => ("csharp", "C#"),
        "java" => ("java", "Java"),
        "kt" | "kts" => ("kotlin", "Kotlin"),
        "php" => ("php", "PHP"),
        "rb" => ("ruby", "Ruby"),
        "lua" => ("lua", "Lua"),
        "sh" | "bash" | "zsh" | "fish" | "ksh" => ("bash", "Shell"),
        "sql" => ("sql", "SQL"),
        "json" | "jsonc" | "json5" => ("json", "JSON"),
        "yml" | "yaml" => ("yaml", "YAML"),
        "toml" => ("toml", "TOML"),
        "ini" | "cfg" | "conf" | "env" | "properties" | "service" | "socket" | "timer" | "cnf" => ("toml", "Config"),
        "mk" => ("make", "Makefile"),
        "css" | "scss" | "less" => ("css", "CSS"),
        "md" | "markdown" => ("markdown", "Markdown"),
        "proto" => ("proto", "Protocol Buffers"),
        "diff" | "patch" => ("diff", "Diff"),
        _ => match text.lines().next().filter(|line| line.starts_with("#!")) {
            Some(line) if line.contains("python") => ("python", "Python"),
            Some(line) if line.contains("node") => ("javascript", "JavaScript"),
            Some(line) if line.contains("sh") => ("bash", "Shell"),
            _ => ("text", "Plain text"),
        },
    }
}
