//! What each language looks like. Names in `files` that start with `=` are whole file names.

use super::{Kind, Lang};

const NONE: Lang = Lang { name: "", files: "", kind: Kind::Code, line: &[], block: &[], long: &[], quotes: "\"", meta: "", sigil: "", keywords: "", types: "", any_case: false };
const C: Lang = Lang { line: &["//"], block: &[("/*", "*/")], quotes: "\"'", ..NONE };
const JS: Lang = Lang {
    name: "JavaScript",
    files: "js mjs cjs jsx es6",
    meta: "@",
    long: &[("`", "`")],
    keywords: "abstract as asserts async await break case catch class const continue debugger declare default delete do else enum export extends false finally for from function get if implements import in infer instanceof interface is keyof let module namespace new null of override private protected public readonly return satisfies set static super switch this throw true try type typeof undefined unique var void while with yield",
    types: "any bigint boolean never number object string symbol unknown",
    ..C
};

pub const ALL: &[Lang] = &[
    Lang {
        name: "Rust",
        files: "rs",
        meta: "#",
        keywords: "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while yield union",
        types: "bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize",
        ..C
    },
    Lang {
        name: "C++",
        files: "c h cpp hpp cc hh cxx hxx ino inl m mm cu glsl vert frag hlsl metal",
        meta: "#",
        keywords: "alignas alignof asm auto break case catch class concept const consteval constexpr constinit const_cast continue co_await co_return co_yield decltype default delete do dynamic_cast else enum explicit export extern false final for friend goto if inline mutable namespace new noexcept nullptr operator override private protected public register reinterpret_cast requires return sizeof static static_assert static_cast struct switch template this throw true try typedef typeid typename union using virtual volatile while restrict NULL",
        types: "bool char double float int long short signed unsigned void wchar_t size_t ssize_t int8_t int16_t int32_t int64_t uint8_t uint16_t uint32_t uint64_t string vector vec2 vec3 vec4 mat4",
        ..C
    },
    Lang {
        name: "C#",
        files: "cs csx",
        meta: "#",
        long: &[("\"\"\"", "\"\"\""), ("@\"", "\""), ("$@\"", "\"")],
        keywords: "abstract as async await base break case catch checked class const continue default delegate do else enum event explicit extern false finally fixed for foreach get if implicit in init interface internal is lock namespace new null operator out override params partial private protected public readonly record ref required return sealed set sizeof stackalloc static struct switch this throw true try typeof unchecked unsafe using value var virtual volatile when where while with yield",
        types: "bool byte char decimal double dynamic float int long object sbyte short string uint ulong ushort void nint nuint",
        ..C
    },
    Lang {
        name: "Java",
        files: "java kt kts scala sc groovy gradle dart",
        meta: "@",
        long: &[("\"\"\"", "\"\"\"")],
        keywords: "abstract actual annotation as assert async await break by case catch class companion const continue data def default do else enum expect export extends extension external factory false final finally for fun get goto if implements import in infix init inline inner instanceof interface internal is late lateinit let library match mixin native new non-sealed null object open operator out override package part permits private protected public record reified required rethrow return sealed set static strictfp super suspend switch synchronized tailrec this throw throws trait transient true try typealias val var vararg volatile when where while with yield",
        types: "boolean byte char double float int long short void String Int Long Double Float Boolean Unit Any Nothing num dynamic bool",
        ..C
    },
    Lang {
        name: "Swift",
        files: "swift",
        meta: "@#",
        long: &[("\"\"\"", "\"\"\"")],
        keywords: "actor any as associatedtype async await break case catch class continue convenience default defer deinit do else enum extension fallthrough false fileprivate final for func get guard if import in indirect infix init inout internal is isolated lazy let mutating nil nonisolated nonmutating open operator optional override postfix prefix private protocol public repeat required rethrows return self Self set some static struct subscript super switch throw throws true try typealias unowned var weak where while willSet didSet",
        types: "Int Double Float String Bool Character Void Any AnyObject UInt",
        ..C
    },
    Lang {
        name: "Go",
        files: "go",
        long: &[("`", "`")],
        keywords: "break case chan const continue default defer else fallthrough false for func go goto if import interface iota map nil package range return select struct switch true type var",
        types: "any bool byte complex64 complex128 error float32 float64 int int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr",
        ..C
    },
    JS,
    Lang {
        name: "TypeScript",
        files: "ts tsx mts cts",
        ..JS
    },
    Lang {
        name: "PHP",
        files: "php phtml",
        line: &["//", "#"],
        sigil: "$",
        keywords: "abstract and array as break callable case catch class clone const continue declare default do echo else elseif empty enddeclare endfor endforeach endif endswitch endwhile enum extends false final finally fn for foreach function global goto if implements include include_once instanceof insteadof interface isset list match namespace new null or print private protected public readonly require require_once return static switch throw trait true try unset use var while xor yield",
        types: "bool float int iterable mixed never object string void",
        ..C
    },
    Lang {
        name: "Zig",
        files: "zig",
        line: &["//"],
        quotes: "\"'",
        meta: "@",
        keywords: "addrspace align allowzero and anyframe anytype asm async await break callconv catch comptime const continue defer else enum errdefer error export extern false fn for if inline linksection noalias noinline nosuspend null opaque or orelse packed pub resume return struct suspend switch test threadlocal true try undefined union unreachable usingnamespace var volatile while",
        types: "bool f16 f32 f64 f128 i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize void type anyerror noreturn",
        ..NONE
    },
    Lang {
        name: "Python",
        files: "py pyw pyi ipy =sconstruct =wscript",
        line: &["#"],
        long: &[("\"\"\"", "\"\"\""), ("'''", "'''")],
        quotes: "\"'",
        meta: "@",
        keywords: "False None True and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return self try type while with yield",
        types: "bool bytes dict float int list object set str tuple complex range",
        ..NONE
    },
    Lang {
        name: "Ruby",
        files: "rb rake gemspec =rakefile =gemfile =podfile =vagrantfile",
        line: &["#"],
        block: &[("=begin", "=end")],
        quotes: "\"'`",
        sigil: "@$",
        keywords: "alias and begin break case class def defined? do else elsif end ensure false for if in module next nil not or raise redo require require_relative rescue retry return self super then true undef unless until when while yield attr_accessor attr_reader attr_writer private protected public puts",
        ..NONE
    },
    Lang {
        name: "Perl",
        files: "pl pm t",
        line: &["#"],
        quotes: "\"'",
        sigil: "$@%",
        keywords: "and cmp do each else elsif eq for foreach ge gt if keys last le local lt my ne next no not or our package print push qw redo ref require return shift sub undef unless until use values while xor",
        ..NONE
    },
    Lang {
        name: "Lua",
        files: "lua luau",
        line: &["--"],
        block: &[("--[[", "]]")],
        long: &[("[[", "]]")],
        quotes: "\"'",
        keywords: "and break do else elseif end false for function goto if in local nil not or repeat return self then true until while",
        ..NONE
    },
    Lang {
        name: "Shell",
        files: "sh bash zsh fish ksh command =bashrc =zshrc =profile =bash_profile =zprofile =bash_aliases",
        line: &["#"],
        quotes: "\"'`",
        sigil: "$",
        keywords: "alias break case cd continue do done echo elif else end esac eval exec exit export fi for function if in local printf read readonly return set shift source sudo test then trap unset until while",
        ..NONE
    },
    Lang {
        name: "PowerShell",
        files: "ps1 psm1 psd1",
        line: &["#"],
        block: &[("<#", "#>")],
        long: &[("@\"", "\"@"), ("@'", "'@")],
        quotes: "\"'",
        sigil: "$",
        keywords: "begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach from function hidden if in param process return static switch throw trap try until using while workflow",
        any_case: true,
        ..NONE
    },
    Lang {
        name: "Batch",
        files: "bat cmd",
        line: &["rem", "::", "@rem"],
        sigil: "%",
        keywords: "call cd chdir cls copy del dir do echo else endlocal errorlevel equ exist exit for geq goto gtr if in leq lss md mkdir move neq not nul off on path pause popd pushd rd ren rmdir set setlocal shift start title type xcopy robocopy defined",
        any_case: true,
        ..NONE
    },
    Lang {
        name: "SQL",
        files: "sql ddl dml psql",
        line: &["--"],
        block: &[("/*", "*/")],
        quotes: "'\"`",
        keywords: "add all alter and any as asc auto_increment begin between by cascade case check column commit constraint create cross current_timestamp database default delete desc distinct drop each else end except exists explain false foreign from full function grant group having if in index inner insert intersect into is join key left like limit natural not null offset on or order outer over partition primary procedure references replace returning revoke right rollback row select set table temporary then to top transaction trigger true truncate union unique update using values view when where while with",
        types: "bigint binary bit blob boolean char character date datetime decimal double float int integer interval json jsonb money nchar numeric nvarchar real serial smallint text time timestamp tinyint uuid varbinary varchar",
        any_case: true,
        ..NONE
    },
    Lang {
        name: "R",
        files: "r rmd",
        line: &["#"],
        quotes: "\"'",
        keywords: "break else FALSE for function if in Inf NA NaN next NULL repeat return TRUE while library require",
        ..NONE
    },
    Lang {
        name: "Haskell",
        files: "hs lhs elm",
        line: &["--"],
        block: &[("{-", "-}")],
        keywords: "case class data default deriving do else foreign forall if import in infix infixl infixr instance let module newtype of qualified then type where as hiding exposing port",
        ..NONE
    },
    Lang {
        name: "Elixir",
        files: "ex exs erl hrl",
        line: &["#", "%%"],
        long: &[("\"\"\"", "\"\"\"")],
        meta: "@",
        keywords: "after alias and case catch cond def defdelegate defexception defguard defimpl defmacro defmodule defp defprotocol defstruct do else end false fn for if import in nil not or quote raise receive require rescue super true try unless unquote use when with",
        ..NONE
    },
    Lang {
        name: "Makefile",
        files: "mk mak =makefile =gnumakefile =justfile",
        line: &["#"],
        quotes: "\"'",
        sigil: "$",
        keywords: "define else endef endif export ifdef ifeq ifndef ifneq include override unexport vpath",
        ..NONE
    },
    Lang {
        name: "CMake",
        files: "cmake =cmakelists.txt =cmakelists",
        line: &["#"],
        sigil: "$",
        keywords: "add_executable add_library cmake_minimum_required else elseif endforeach endfunction endif endmacro endwhile foreach function if include macro message option project return set while find_package target_link_libraries target_include_directories and not or on off true false public private interface",
        any_case: true,
        ..NONE
    },
    Lang {
        name: "Dockerfile",
        files: "dockerfile =dockerfile =containerfile",
        line: &["#"],
        quotes: "\"'",
        sigil: "$",
        keywords: "add arg as cmd copy entrypoint env expose from healthcheck label maintainer onbuild run shell stopsignal user volume workdir",
        any_case: true,
        ..NONE
    },
    Lang { name: "CSS", files: "css scss sass less styl", kind: Kind::Css, line: &["//"], block: &[("/*", "*/")], quotes: "\"'", ..NONE },
    Lang { name: "HTML", files: "html htm xhtml xml svg vue svelte astro xaml csproj vbproj fsproj props targets config plist rss atom xsd xsl xslt wsdl resx storyboard xib kml gpx dae wxs nuspec", kind: Kind::Markup, ..NONE },
    Lang { name: "JSON", files: "json jsonc json5 geojson webmanifest map ipynb jsonl ndjson code-workspace =eslintrc =prettierrc =babelrc", line: &["//"], block: &[("/*", "*/")], keywords: "true false null", ..NONE },
    Lang { name: "YAML", files: "yaml yml =clang-format =clang-tidy", kind: Kind::Yaml, line: &["#"], quotes: "\"'", keywords: "true false null yes no on off", ..NONE },
    Lang { name: "TOML", files: "toml =pipfile =poetry.lock =cargo.lock", kind: Kind::Ini, line: &["#"], long: &[("\"\"\"", "\"\"\""), ("'''", "'''")], quotes: "\"'", keywords: "true false inf nan", ..NONE },
    Lang { name: "Properties", files: "ini cfg conf properties env inf reg desktop editorconfig gitconfig service url =env =gitconfig =editorconfig =npmrc =gitmodules", kind: Kind::Ini, line: &["#", ";"], quotes: "\"'", keywords: "true false yes no on off", ..NONE },
    Lang { name: "Git list", files: "gitignore dockerignore npmignore gitattributes =gitignore =gitattributes =dockerignore =codeowners", line: &["#"], quotes: "", ..NONE },
    Lang { name: "Markdown", files: "md markdown mdown mkd mdx rst", kind: Kind::Markdown, ..NONE },
    Lang { name: "Diff", files: "diff patch rej", kind: Kind::Diff, ..NONE },
    Lang { name: "Log", files: "log out err", kind: Kind::Log, ..NONE },
];
