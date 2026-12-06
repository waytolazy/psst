//! Monochrome Phosphor icons for files and folders, picked by file name and
//! extension.

use egui_phosphor::regular as icon;

/// Icon for a folder row.
pub fn folder_icon(expanded: bool) -> &'static str {
    if expanded {
        icon::FOLDER_OPEN
    } else {
        icon::FOLDER
    }
}

/// Icon for a file, chosen by its exact name first and its extension second.
pub fn file_icon(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if let Some(ic) = by_name(&lower) {
        return ic;
    }
    match lower.rsplit_once('.') {
        // A leading dot is a hidden file, not an extension (".env").
        Some((stem, ext)) if !stem.is_empty() => by_extension(ext),
        _ => icon::FILE,
    }
}

fn by_name(lower: &str) -> Option<&'static str> {
    Some(match lower {
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" | ".git" => icon::GIT_BRANCH,
        "cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "gemfile" | "composer.json" => icon::PACKAGE,
        "cargo.lock" | "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "bun.lockb" | "bun.lock"
        | "poetry.lock" | "uv.lock" | "gemfile.lock" | "composer.lock" | "go.sum" | "flake.lock" => icon::LOCK_SIMPLE,
        "dockerfile" | "containerfile" | "docker-compose.yml" | "docker-compose.yaml" | "compose.yml"
        | "compose.yaml" => icon::CUBE,
        "makefile" | "gnumakefile" | "justfile" | "cmakelists.txt" | "rakefile" | "build.rs" => icon::HAMMER,
        "license" | "license.md" | "license.txt" | "licence" | "licence.md" | "copying" | "notice" => icon::SCALES,
        "readme" | "readme.md" | "readme.txt" | "readme.rst" => icon::BOOK_OPEN,
        ".env" | ".env.local" | ".env.example" | ".env.development" | ".env.production" | ".env.test" => {
            icon::KEY
        }
        ".editorconfig" | ".prettierrc" | ".eslintrc" | ".npmrc" | ".nvmrc" | ".rustfmt.toml" | "rustfmt.toml"
        | ".clang-format" | ".dockerignore" | ".npmignore" => icon::GEAR,
        _ => return None,
    })
}

fn by_extension(ext: &str) -> &'static str {
    match ext {
        "rs" => icon::FILE_RS,
        "js" | "mjs" | "cjs" => icon::FILE_JS,
        "jsx" => icon::FILE_JSX,
        "ts" | "mts" | "cts" => icon::FILE_TS,
        "tsx" => icon::FILE_TSX,
        "py" | "pyi" | "pyw" => icon::FILE_PY,
        "md" | "mdx" | "markdown" => icon::FILE_MD,
        "json" | "jsonc" | "json5" | "ndjson" => icon::BRACKETS_CURLY,
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "config" | "properties" | "plist" => icon::GEAR,
        "lock" => icon::LOCK_SIMPLE,
        "html" | "htm" | "xhtml" => icon::FILE_HTML,
        "css" | "scss" | "sass" | "less" => icon::FILE_CSS,
        "vue" => icon::FILE_VUE,
        "c" | "h" => icon::FILE_C,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => icon::FILE_CPP,
        "cs" => icon::FILE_C_SHARP,
        "sql" | "sqlite" | "sqlite3" | "db" => icon::DATABASE,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "bat" | "cmd" | "nu" => icon::TERMINAL,
        "png" => icon::FILE_PNG,
        "jpg" | "jpeg" => icon::FILE_JPG,
        "svg" => icon::FILE_SVG,
        "gif" | "webp" | "bmp" | "ico" | "icns" | "tif" | "tiff" | "avif" | "heic" => icon::FILE_IMAGE,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => icon::FILE_AUDIO,
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => icon::FILE_VIDEO,
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar" | "jar" => icon::FILE_ZIP,
        "pdf" => icon::FILE_PDF,
        "csv" | "tsv" => icon::FILE_CSV,
        "doc" | "docx" | "odt" | "rtf" => icon::FILE_DOC,
        "xls" | "xlsx" | "ods" => icon::FILE_XLS,
        "ppt" | "pptx" | "odp" => icon::FILE_PPT,
        "txt" | "text" | "log" | "rst" | "adoc" => icon::FILE_TEXT,
        "go" | "java" | "kt" | "kts" | "swift" | "rb" | "php" | "lua" | "zig" | "nim" | "dart" | "scala" | "clj"
        | "ex" | "exs" | "erl" | "hs" | "ml" | "mli" | "fs" | "fsx" | "r" | "jl" | "pl" | "pm" | "m" | "mm"
        | "v" | "sv" | "vhd" | "asm" | "s" | "wat" | "xml" | "xsl" | "graphql" | "gql" | "proto" | "tf"
        | "nix" | "el" | "vim" | "svelte" | "astro" => icon::FILE_CODE,
        "pem" | "crt" | "cer" | "key" | "pub" | "p12" | "pfx" | "gpg" | "asc" => icon::KEY,
        "ttf" | "otf" | "woff" | "woff2" => icon::TEXT_AA,
        "wasm" | "exe" | "dll" | "so" | "dylib" | "a" | "o" | "bin" | "class" | "pyc" => icon::CUBE,
        _ => icon::FILE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders() {
        assert_eq!(folder_icon(false), icon::FOLDER);
        assert_eq!(folder_icon(true), icon::FOLDER_OPEN);
    }

    #[test]
    fn by_extension_is_case_insensitive() {
        assert_eq!(file_icon("main.rs"), icon::FILE_RS);
        assert_eq!(file_icon("MAIN.RS"), icon::FILE_RS);
        assert_eq!(file_icon("app.test.tsx"), icon::FILE_TSX);
        assert_eq!(file_icon("notes.md"), icon::FILE_MD);
        assert_eq!(file_icon("data.json"), icon::BRACKETS_CURLY);
        assert_eq!(file_icon("config.yaml"), icon::GEAR);
        assert_eq!(file_icon("photo.JPG"), icon::FILE_JPG);
        assert_eq!(file_icon("script.py"), icon::FILE_PY);
    }

    #[test]
    fn special_names_win_over_extensions() {
        assert_eq!(file_icon("Cargo.toml"), icon::PACKAGE);
        assert_eq!(file_icon("Cargo.lock"), icon::LOCK_SIMPLE);
        assert_eq!(file_icon(".gitignore"), icon::GIT_BRANCH);
        assert_eq!(file_icon("README.md"), icon::BOOK_OPEN);
        assert_eq!(file_icon("Dockerfile"), icon::CUBE);
    }

    #[test]
    fn unknown_and_odd_names() {
        assert_eq!(file_icon("mystery"), icon::FILE);
        assert_eq!(file_icon("archive.unknownext"), icon::FILE);
        // A dotfile's name is not an extension.
        assert_eq!(file_icon(".rs"), icon::FILE);
        assert_eq!(file_icon(""), icon::FILE);
        assert_eq!(file_icon("trailing."), icon::FILE);
        assert_eq!(file_icon("ünïcödé.lock"), icon::LOCK_SIMPLE);
    }
}
