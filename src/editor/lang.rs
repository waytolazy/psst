//! Per-language facts that syntect doesn't provide: comment tokens, syntax
//! aliases for extensions missing from syntect's default set, indentation hints.

use std::path::Path;

/// How a language writes comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CommentStyle {
    pub line: Option<&'static str>,
    pub block: Option<(&'static str, &'static str)>,
}

const C_LIKE: CommentStyle = CommentStyle { line: Some("//"), block: Some(("/*", "*/")) };
const HASH: CommentStyle = CommentStyle { line: Some("#"), block: None };
const DASH: CommentStyle = CommentStyle { line: Some("--"), block: None };
const SEMI: CommentStyle = CommentStyle { line: Some(";"), block: None };
const PERCENT: CommentStyle = CommentStyle { line: Some("%"), block: None };
const XML: CommentStyle = CommentStyle { line: None, block: Some(("<!--", "-->")) };
const CSS: CommentStyle = CommentStyle { line: None, block: Some(("/*", "*/")) };

/// Lower-cased extension, or the lower-cased file name for extension-less files.
pub fn ext_or_name(path: &Path) -> String {
    path.extension()
        .or_else(|| path.file_name())
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Comment tokens for a file, from its extension/name and syntect syntax name.
pub fn comment_style(path: &Path, syntax_name: &str) -> CommentStyle {
    let ext = ext_or_name(path);
    let by_ext = match ext.as_str() {
        "rs" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "m" | "mm" | "java" | "js" | "jsx"
        | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "go" | "swift" | "kt" | "kts" | "scala" | "sc"
        | "cs" | "dart" | "zig" | "v" | "groovy" | "gradle" | "jsonc" | "json5" | "proto" | "glsl"
        | "hlsl" | "wgsl" | "vert" | "frag" | "sol" | "php" | "d" | "fs" | "fsx" | "as" | "hx" => Some(C_LIKE),
        "py" | "pyi" | "pyw" | "sh" | "bash" | "zsh" | "fish" | "rb" | "pl" | "pm" | "r" | "yaml" | "yml"
        | "toml" | "conf" | "cfg" | "ini" | "env" | "mk" | "makefile" | "gnumakefile" | "dockerfile"
        | "cmake" | "cmakelists.txt" | "nim" | "ex" | "exs" | "jl" | "ps1" | "psm1" | "tf" | "hcl"
        | "nix" | "gitignore" | ".gitignore" | "dockerignore" | "editorconfig" | "properties" | "tcl"
        | "coffee" | "cr" | "rake" | "gemspec" | "awk" | "gd" | "just" | "justfile" | "bzl" | "star"
        | "build" | "workspace" => Some(HASH),
        "sql" | "lua" | "hs" | "elm" | "ada" | "adb" | "ads" | "purs" | "agda" => Some(DASH),
        "lisp" | "el" | "clj" | "cljs" | "cljc" | "edn" | "scm" | "ss" | "rkt" | "asm" | "s" | "nasm" => {
            Some(SEMI)
        }
        "tex" | "sty" | "cls" | "bib" | "erl" | "hrl" | "matlab" | "pro" => Some(PERCENT),
        "html" | "htm" | "xhtml" | "xml" | "svg" | "plist" | "xsd" | "xsl" | "vue" | "svelte" | "md"
        | "markdown" | "mdx" => Some(XML),
        "css" | "scss" | "less" => Some(if ext == "css" { CSS } else { C_LIKE }),
        "vim" | "vimrc" => Some(CommentStyle { line: Some("\""), block: None }),
        "bat" | "cmd" => Some(CommentStyle { line: Some("REM"), block: None }),
        "vb" | "vbs" => Some(CommentStyle { line: Some("'"), block: None }),
        "ml" | "mli" => Some(CommentStyle { line: None, block: Some(("(*", "*)")) }),
        _ => None,
    };
    if let Some(s) = by_ext {
        return s;
    }
    match syntax_name {
        "Rust" | "C" | "C++" | "C#" | "Java" | "JavaScript" | "Go" | "Scala" | "Objective-C" | "Objective-C++"
        | "D" | "Groovy" | "ActionScript" | "JSON" => C_LIKE,
        "Python" | "Ruby" | "Perl" | "R" | "YAML" | "Makefile" | "Bourne Again Shell (bash)" | "Shell-Unix-Generic"
        | "TCL" => HASH,
        "SQL" | "Lua" | "Haskell" => DASH,
        "Lisp" | "Clojure" => SEMI,
        "LaTeX" | "TeX" | "Erlang" | "MATLAB" => PERCENT,
        "HTML" | "XML" | "Markdown" => XML,
        "CSS" => CSS,
        "Batch File" => CommentStyle { line: Some("REM"), block: None },
        "OCaml" => CommentStyle { line: None, block: Some(("(*", "*)")) },
        _ => NO_COMMENTS,
    }
}

/// Unknown languages: no comment style (toggle does nothing).
const NO_COMMENTS: CommentStyle = CommentStyle { line: None, block: None };

/// Syntect extension to use for extensions its default set lacks.
pub fn syntax_alias(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "ts" | "tsx" | "mts" | "cts" | "jsx" | "mjs" | "cjs" | "json5" => "js",
        "jsonc" => "json",
        "svg" | "plist" | "xsd" | "xsl" | "csproj" | "vcxproj" => "xml",
        "vue" | "svelte" | "xhtml" => "html",
        "zsh" | "fish" | "env" | "dockerfile" | "justfile" | "just" => "sh",
        "kt" | "kts" | "gradle" => "groovy",
        "scss" | "less" => "css",
        "mdx" => "md",
        "hh" | "hxx" => "hpp",
        "pyi" | "pyw" | "bzl" | "star" | "gd" => "py",
        _ => return None,
    })
}

/// Python-like languages indent after a trailing `:`.
pub fn colon_indents(syntax_name: &str) -> bool {
    matches!(syntax_name, "Python" | "Nim" | "YAML")
}

/// Markdown files get a rendered preview.
pub fn is_markdown(path: &Path) -> bool {
    matches!(ext_or_name(path).as_str(), "md" | "markdown" | "mdown" | "mkd" | "mdx")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_tokens_per_language() {
        let p = |s: &str| Path::new(s).to_path_buf();
        assert_eq!(comment_style(&p("a.rs"), "Rust").line, Some("//"));
        assert_eq!(comment_style(&p("a.py"), "Python").line, Some("#"));
        assert_eq!(comment_style(&p("a.sql"), "SQL").line, Some("--"));
        assert_eq!(comment_style(&p("a.lua"), "Lua").line, Some("--"));
        assert_eq!(comment_style(&p("a.clj"), "Clojure").line, Some(";"));
        assert_eq!(comment_style(&p("a.tex"), "LaTeX").line, Some("%"));
        assert_eq!(comment_style(&p("a.toml"), "Plain Text").line, Some("#"));
        assert_eq!(comment_style(&p("Makefile"), "Makefile").line, Some("#"));
        assert_eq!(comment_style(&p("Dockerfile"), "Plain Text").line, Some("#"));
        assert_eq!(comment_style(&p("a.ts"), "JavaScript").line, Some("//"));
        let html = comment_style(&p("a.html"), "HTML");
        assert_eq!(html.line, None);
        assert_eq!(html.block, Some(("<!--", "-->")));
        assert_eq!(comment_style(&p("a.css"), "CSS").block, Some(("/*", "*/")));
        assert_eq!(comment_style(&p("a.scss"), "CSS").line, Some("//"));
        assert_eq!(comment_style(&p("x.unknown"), "Rust").line, Some("//"));
        assert_eq!(comment_style(&p("x.unknown"), "Plain Text"), CommentStyle::default());
        assert_eq!(comment_style(&p("A.RS"), "Plain Text").line, Some("//"));
    }

    #[test]
    fn aliases_and_markdown() {
        assert_eq!(syntax_alias("tsx"), Some("js"));
        assert_eq!(syntax_alias("rs"), None);
        assert!(is_markdown(Path::new("README.md")));
        assert!(is_markdown(Path::new("x.MARKDOWN")));
        assert!(!is_markdown(Path::new("x.txt")));
        assert!(colon_indents("Python"));
        assert!(!colon_indents("Rust"));
    }
}
