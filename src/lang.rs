//! Language detection by file name, extension and shebang.

use crate::hash::FastMap;
use std::sync::OnceLock;

pub type LangId = u16;

pub struct Language {
    pub name: &'static str,
    exts: &'static [&'static str],
    files: &'static [&'static str],
    interpreters: &'static [&'static str],
}

macro_rules! langs {
    ($( $name:literal : [$($e:literal),*] $([$($f:literal),*])? $({$($i:literal),*})? ;)*) => {
        &[$(Language {
            name: $name,
            exts: &[$($e),*],
            files: &[$($($f),*)?],
            interpreters: &[$($($i),*)?],
        }),*]
    };
}

/// `Name: [extensions] [file names] {interpreters}` — extensions and file names
/// are matched case-insensitively.
pub static LANGUAGES: &[Language] = langs! {
    "ActionScript": ["as"];
    "Ada": ["ada", "adb", "ads"];
    "AppleScript": ["applescript"] {"osascript"};
    "Arduino": ["ino"];
    "AsciiDoc": ["adoc", "asciidoc"];
    "Assembly": ["asm", "s", "nasm"];
    "Astro": ["astro"];
    "AutoHotkey": ["ahk"];
    "AWK": ["awk"] {"awk", "gawk", "mawk", "nawk"};
    "Bash": ["bash"] {"bash"};
    "Batch": ["bat", "cmd"];
    "Bazel": ["bzl", "bazel"] ["build", "build.bazel", "workspace", "workspace.bazel", "module.bazel"];
    "Bicep": ["bicep"];
    "C": ["c"];
    "C Header": ["h"];
    "C#": ["cs", "csx"];
    "C++": ["cc", "cpp", "cxx", "c++", "tpp", "cppm", "ixx"];
    "C++ Header": ["hh", "hpp", "hxx", "inl", "ipp", "h++"];
    "Cap'n Proto": ["capnp"];
    "Clojure": ["clj", "cljc", "cljs", "edn"];
    "CMake": ["cmake"] ["cmakelists.txt"];
    "COBOL": ["cob", "cbl", "cobol", "cpy"];
    "CoffeeScript": ["coffee"];
    "Common Lisp": ["lisp", "lsp", "asd"];
    "Crystal": ["cr"] {"crystal"};
    "CSS": ["css"];
    "CUDA": ["cu", "cuh"];
    "CUE": ["cue"];
    "Cython": ["pyx", "pxd", "pxi"];
    "D": ["d"];
    "Dart": ["dart"];
    "Device Tree": ["dts", "dtsi"];
    "Dhall": ["dhall"];
    "Dockerfile": ["dockerfile"] ["dockerfile", "containerfile"];
    "Elixir": ["ex", "exs"] {"elixir"};
    "Elm": ["elm"];
    "Emacs Lisp": ["el"];
    "Erlang": ["erl", "hrl"] ["rebar.config"] {"escript"};
    "F#": ["fs", "fsi", "fsx"];
    "Fennel": ["fnl"];
    "Fish": ["fish"] {"fish"};
    "Fortran": ["f", "for", "ftn", "f77", "f90", "f95", "f03", "f08"];
    "GDScript": ["gd"];
    "Gherkin": ["feature"];
    "Gleam": ["gleam"];
    "GLSL": ["glsl", "vert", "frag", "geom", "comp", "tesc", "tese"];
    "Go": ["go"];
    "GraphQL": ["graphql", "gql"];
    "Groovy": ["groovy", "gradle", "gvy"] ["jenkinsfile"] {"groovy"};
    "Haml": ["haml"];
    "Handlebars": ["hbs", "handlebars", "mustache"];
    "Haskell": ["hs", "lhs"] {"runhaskell", "runghc"};
    "Haxe": ["hx"];
    "HCL": ["hcl", "tf", "tfvars"];
    "HLSL": ["hlsl"];
    "HTML": ["html", "htm", "xhtml"];
    "INI": ["ini"];
    "Java": ["java"];
    "JavaScript": ["js", "mjs", "cjs"] {"node", "nodejs"};
    "Jinja": ["j2", "jinja", "jinja2"];
    "JSON": ["json", "jsonc", "json5"];
    "Jsonnet": ["jsonnet", "libsonnet"];
    "JSX": ["jsx"];
    "Julia": ["jl"] {"julia"};
    "Just": ["just"] ["justfile"] {"just"};
    "Kotlin": ["kt", "kts"];
    "Lean": ["lean"];
    "LESS": ["less"];
    "Linker Script": ["ld", "lds"];
    "Liquid": ["liquid"];
    "Lua": ["lua", "luau"] {"lua", "luajit"};
    "M4": ["m4"];
    "Makefile": ["mk", "mak", "make"] ["makefile", "gnumakefile"] {"make"};
    "Markdown": ["md", "markdown", "mdown", "mkd"];
    "MDX": ["mdx"];
    "Meson": [] ["meson.build", "meson_options.txt", "meson.options"];
    "Metal": ["metal"];
    "Mojo": ["mojo"];
    "Nim": ["nim", "nims", "nimble"];
    "Nix": ["nix"];
    "Nushell": ["nu"] {"nu"};
    "Objective-C": ["m"];
    "Objective-C++": ["mm"];
    "OCaml": ["ml", "mli", "re", "rei"] {"ocaml"};
    "Odin": ["odin"];
    "Org": ["org"];
    "Pascal": ["pas", "dpr"];
    "Perl": ["pl", "pm"] {"perl"};
    "PHP": ["php"] {"php"};
    "Plain Text": ["txt", "text"];
    "PowerShell": ["ps1", "psm1", "psd1"] {"pwsh", "powershell"};
    "Prisma": ["prisma"];
    "Prolog": ["pro", "prolog"] {"swipl"};
    "Protocol Buffers": ["proto"];
    "Pug": ["pug", "jade"];
    "Puppet": ["pp"];
    "PureScript": ["purs"];
    "Python": ["py", "pyi", "pyw"] ["sconstruct", "sconscript"] {"python", "pypy", "uv"};
    "QML": ["qml"];
    "R": ["r"] {"rscript"};
    "Racket": ["rkt"] {"racket"};
    "Raku": ["raku", "rakumod", "p6", "pm6"] {"raku", "perl6"};
    "Razor": ["cshtml", "razor"];
    "ReScript": ["res", "resi"];
    "reStructuredText": ["rst"];
    "Ruby": ["rb", "rake", "gemspec", "ru"] ["rakefile", "gemfile", "podfile", "vagrantfile", "brewfile", "fastfile", "guardfile"] {"ruby"};
    "Ruby HTML": ["erb", "rhtml"];
    "Rust": ["rs"];
    "Sass": ["sass", "scss"];
    "Scala": ["scala", "sc"] {"scala"};
    "Scheme": ["scm", "ss", "sld"] {"guile", "chicken"};
    "Shell": ["sh", "ksh"] ["pkgbuild"] {"sh", "dash", "ash", "ksh", "mksh"};
    "Solidity": ["sol"];
    "SQL": ["sql"];
    "Starlark": ["star"];
    "Stylus": ["styl"];
    "Svelte": ["svelte"];
    "Swift": ["swift"] {"swift"};
    "SystemVerilog": ["sv", "svh"];
    "Tcl": ["tcl"] {"tclsh", "wish"};
    "TeX": ["tex", "sty", "ltx"];
    "Thrift": ["thrift"];
    "TOML": ["toml"];
    "TSX": ["tsx"];
    "Twig": ["twig"];
    "TypeScript": ["ts", "mts", "cts"] {"deno", "bun", "ts-node", "tsx"};
    "Typst": ["typ"];
    "Vala": ["vala"];
    "Verilog": ["v", "vh"];
    "VHDL": ["vhd", "vhdl"];
    "Vim Script": ["vim"];
    "Visual Basic": ["vb", "vbs"];
    "Vue": ["vue"];
    "WebAssembly": ["wat", "wast"];
    "WGSL": ["wgsl"];
    "XAML": ["xaml"];
    "XML": ["xml", "xsd", "xsl", "xslt"];
    "YAML": ["yaml", "yml"];
    "Zig": ["zig", "zon"];
    "Zsh": ["zsh"] {"zsh"};
};

/// Languages left out of totals unless explicitly included.
pub const DEFAULT_EXCLUDED: &[&str] = &["SQL", "JSON"];

pub fn count() -> usize {
    LANGUAGES.len()
}

pub fn name(id: LangId) -> &'static str {
    LANGUAGES[id as usize].name
}

/// Looks up a language by name, ignoring case, spaces, and punctuation
/// differences like "c++"/"cpp" being written out.
pub fn find(query: &str) -> Option<LangId> {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let q = norm(query);
    let alias = match q.as_str() {
        "cpp" => "c++",
        "cppheader" | "hpp" => "c++header",
        "csharp" | "cs" => "c#",
        "fsharp" => "f#",
        "js" => "javascript",
        "ts" => "typescript",
        "py" => "python",
        "rb" => "ruby",
        "sh" => "shell",
        "text" | "txt" | "plaintext" => "plaintext",
        "md" => "markdown",
        "yml" => "yaml",
        "protobuf" => "protocolbuffers",
        "objc" => "objectivec",
        other => other,
    };
    LANGUAGES
        .iter()
        .position(|l| norm(l.name) == alias)
        .map(|i| i as LangId)
}

struct Tables {
    ext: FastMap<&'static [u8], LangId>,
    file: FastMap<&'static [u8], LangId>,
    interp: FastMap<&'static [u8], LangId>,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Tables {
            ext: FastMap::default(),
            file: FastMap::default(),
            interp: FastMap::default(),
        };
        for (i, l) in LANGUAGES.iter().enumerate() {
            let id = i as LangId;
            for e in l.exts {
                t.ext.entry(e.as_bytes()).or_insert(id);
            }
            for f in l.files {
                t.file.entry(f.as_bytes()).or_insert(id);
            }
            for p in l.interpreters {
                t.interp.entry(p.as_bytes()).or_insert(id);
            }
        }
        t
    })
}

pub enum ByName {
    Lang(LangId),
    /// No extension and no known file name: the content may carry a shebang.
    NeedsShebang,
    Unknown,
}

pub fn by_name(name: &[u8]) -> ByName {
    let t = tables();
    let mut buf = [0u8; 64];
    let lower: &[u8] = if name.len() <= buf.len() {
        for (d, s) in buf.iter_mut().zip(name) {
            *d = s.to_ascii_lowercase();
        }
        &buf[..name.len()]
    } else {
        return ByName::Unknown;
    };
    if let Some(&id) = t.file.get(lower) {
        return ByName::Lang(id);
    }
    match lower.iter().rposition(|&b| b == b'.') {
        Some(0) | None => ByName::NeedsShebang,
        Some(dot) => match t.ext.get(&lower[dot + 1..]) {
            Some(&id) => ByName::Lang(id),
            None => ByName::Unknown,
        },
    }
}

/// Detects a language from a `#!` line, e.g. `#!/usr/bin/env -S python3 -u`.
pub fn by_shebang(content: &[u8]) -> Option<LangId> {
    let rest = content.strip_prefix(b"#!")?;
    let line = &rest[..rest
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(rest.len())
        .min(256)];
    let mut words = line
        .split(|&b| b == b' ' || b == b'\t' || b == b'\r')
        .filter(|w| !w.is_empty());
    let first = words.next()?;
    let mut prog = basename(first);
    if prog == b"env" {
        prog = basename(words.find(|w| !w.starts_with(b"-") && !w.contains(&b'='))?);
    }
    let trimmed = {
        let end = prog
            .iter()
            .rposition(|b| !b.is_ascii_digit() && *b != b'.')
            .map_or(0, |i| i + 1);
        &prog[..end]
    };
    let lower: Vec<u8> = trimmed.to_ascii_lowercase();
    tables().interp.get(lower.as_slice()).copied()
}

fn basename(p: &[u8]) -> &[u8] {
    match p.iter().rposition(|&b| b == b'/') {
        Some(i) => &p[i + 1..],
        None => p,
    }
}
