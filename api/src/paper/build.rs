//! Building a paper's PDF. TeX never runs on this server: a build runs in the
//! person's own workspace pod, in a fresh folder of its own under the paper's folder in
//! `.obleth-papers` (no chat's folder), holding only the paper's folder as it was on
//! main when the person asked for the build, with the drafts they had then laid over
//! it, so a build that waits builds what they saw. Its files go to the pod as a tar on
//! standard input, and the PDF, the log and BibTeX's or biber's notes come back as
//! one; the folder goes when the build ends, keeping only TeX's and biber's caches and
//! a good build's output for the paper's next build. A name that climbs out of the
//! folder is refused and links are left out. The command is latexmk with the workspace
//! image's TeX Live by default (OBLETH_CHAT_PAPER_BUILD), with nothing fetched. The
//! engine is pdfLaTeX unless one of the main file's first five lines is
//! `% !TEX program = xelatex` or `lualatex`. latexmk reads no rc file, since one in
//! the paper's folder is Perl it would run; TeX runs with shell escape off (no
//! \write18, no `\input|`, no os.execute or io.popen in LuaLaTeX) and openout_any=p.
//!
//! TeX Live 2026 made openin_any a no-op, biber and BibTeX open a .bib by any path and
//! LuaLaTeX's io.open reads any file, so TeX's own settings cannot keep a co-author's
//! source from reading the builder's other files. The build is confined instead, by
//! the first that works in the pod: a user, mount and process namespace (JAIL) whose
//! root holds only the system's programs, TeX Live, a few /dev nodes and the build's
//! folder, with no network for latexmk and no /proc; or Landlock (CONFINE), with the
//! same reach. Under gVisor namespaces work and Landlock does not; under runc with the
//! default seccomp profile it is the other way round. Where neither works the build
//! does not run, unless OBLETH_CHAT_PAPER_BUILD_UNCONFINED lets it. Tectonic, the other
//! setting, runs untrusted (shell escape off) under the same limits, with its package
//! cache in the person's volume, which it may also write, and the network to fetch
//! the packages a paper uses on its first build.
//!
//! One build runs at a time for a person. One asked for while another runs waits, one
//! waiting build for each paper, and they run in the order asked for. The last
//! build per paper and person is kept with its log and problems and its PDF; the
//! newest build of main with nobody's unsaved text over it is the paper's PDF of main,
//! which everyone in the project may read.

use super::{log, paper_of, Paper};
use crate::code::{
    repo::Repo,
    workspace::{Raw, Shell},
    write::{self, Edit},
};
use crate::config::PaperBuild;
use crate::sandbox::{OwnPod, Sandboxes};
use crate::{auth::Identity, error::ApiError, files::Files, projects::VISIBLE, AppState};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue},
    response::Response,
    Json,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a build may run (with Tectonic, a first one downloads its packages).
pub const BUILD_SECONDS: u64 = 300;
/// The largest PDF kept.
pub const MAX_PDF: usize = 32 * 1024 * 1024;
/// The most a paper's folder may hold to be built.
const MAX_INPUT: i64 = 64 * 1024 * 1024;
/// How long a run stays claimed without word from the replica running it. While the
/// build runs (starting the pod, building, keeping the PDF) the claim is renewed every
/// RENEW, so only a run whose replica stopped outlives it.
const CLAIM_SECONDS: i64 = 120;
/// How often a running build renews its claim.
const RENEW: Duration = Duration::from_secs(30);
/// A build folder older than this was left by a build that is over.
const STALE_MINUTES: u64 = 15;
/// The end of the log kept with a build.
const LOG_KEPT: usize = 20_000;
/// Tectonic's package cache, in the person's volume so it lasts.
pub const CACHE: &str = "/workspace/.cache/tectonic";

/// The folder a paper builds in, in the person's workspace. Chat's own folders there
/// start with a dot, and chats' folders never do.
pub fn folder(paper: Uuid) -> String {
    format!("/workspace/.obleth-papers/{paper}")
}

/// The TeX engine latexmk runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    PdfLatex,
    XeLatex,
    LuaLatex,
}

/// The engine a main file asks for: pdfLaTeX, unless one of its first five lines is
/// `% !TEX program = xelatex` or `lualatex` (or `TS-program`, in any case and spacing).
pub fn engine(main: &str) -> Engine {
    for line in main.lines().take(5) {
        let Some(rest) = line.trim().strip_prefix('%') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('!') else {
            continue;
        };
        let words = rest.trim_start().to_ascii_lowercase();
        let Some(rest) = words.strip_prefix("tex") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest
            .strip_prefix("ts-program")
            .or_else(|| rest.strip_prefix("program"))
        else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        return match value.trim() {
            "xelatex" => Engine::XeLatex,
            "lualatex" => Engine::LuaLatex,
            _ => Engine::PdfLatex,
        };
    }
    Engine::PdfLatex
}

/// How many times latexmk may run the engine in one build.
pub const MAX_RUNS: u32 = 5;

/// The build command, run in the paper's sources with the main file as $1. latexmk
/// reads no rc file, since one in the paper's folder is Perl it would run.
pub fn command(build: PaperBuild, engine: Engine) -> String {
    match build {
        PaperBuild::Tectonic => {
            "tectonic --untrusted --keep-logs --keep-intermediates --chatter minimal --outdir ../out \"$1\"".to_owned()
        }
        PaperBuild::Latexmk => format!(
            "latexmk -norc -e '$max_repeat={MAX_RUNS}' {} -interaction=nonstopmode -halt-on-error -file-line-error -no-shell-escape -outdir=../out \"$1\"",
            match engine {
                Engine::PdfLatex => "-pdf",
                Engine::XeLatex => "-pdfxe",
                Engine::LuaLatex => "-pdflua",
            }
        ),
    }
}

/// Confines what it runs to the folders it is given and the system's programs, then
/// runs the command after `--`: with Landlock, the program and everything it starts
/// may read and run only /usr, /etc and the like, write only in the folders named,
/// read nothing else of the pod (the person's workspace, /proc, /tmp), make no TCP
/// connection but to the ports named (`tcp:443`) and, on kernels that have it, signal
/// nothing outside itself. `ro:<path>` adds a folder to read. Where the kernel has no
/// Landlock it exits 92 without running anything.
pub const CONFINE: &str = r#"import ctypes, os, struct, sys
def stop(why):
    sys.stderr.write("obleth-confine: " + why + "\n")
    sys.exit(92)
args = sys.argv[1:]
if "--" not in args:
    stop("no command")
cut = args.index("--")
opts, cmd = args[:cut], args[cut + 1:]
libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long
def call(*a):
    r = libc.syscall(*a)
    if r < 0:
        stop(os.strerror(ctypes.get_errno()))
    return r
abi = libc.syscall(ctypes.c_long(444), None, ctypes.c_size_t(0), ctypes.c_uint32(1))
if abi < 1:
    stop("Landlock is not available: " + os.strerror(ctypes.get_errno()))
fs = [0x1FFF, 0x3FFF, 0x7FFF, 0x7FFF, 0xFFFF][min(abi, 5) - 1]
net = 3 if abi >= 4 else 0
scoped = 3 if abi >= 6 else 0
size = 24 if abi >= 6 else 16 if abi >= 4 else 8
attr = ctypes.create_string_buffer(struct.pack("=QQQ", fs, net, scoped)[:size], size)
ruleset = call(ctypes.c_long(444), attr, ctypes.c_size_t(size), ctypes.c_uint32(0))
file_rights = (1 | 2 | 4 | 0x4000 | 0x8000) & fs
read = 1 | 4 | 8
def allow(path, rights):
    try:
        fd = os.open(path, os.O_PATH | os.O_CLOEXEC)
    except FileNotFoundError:
        return
    try:
        if not os.path.isdir(path):
            rights &= file_rights
        rule = ctypes.create_string_buffer(struct.pack("=Qi", rights, fd), 12)
        call(ctypes.c_long(445), ctypes.c_int(ruleset), ctypes.c_int(1), rule, ctypes.c_uint32(0))
    finally:
        os.close(fd)
for path in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/var/cache/fontconfig"]:
    allow(path, read)
for path in ["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"]:
    allow(path, 2 | 4 | 0x4000)
for opt in opts:
    if opt.startswith("ro:"):
        allow(opt[3:], read)
    elif opt.startswith("tcp:"):
        if net:
            rule = ctypes.create_string_buffer(struct.pack("=QQ", 2, int(opt[4:])), 16)
            call(ctypes.c_long(445), ctypes.c_int(ruleset), ctypes.c_int(2), rule, ctypes.c_uint32(0))
    else:
        if not os.path.isdir(opt):
            stop("no folder " + opt)
        allow(opt, fs)
if libc.prctl(38, 1, 0, 0, 0) != 0:
    stop("no_new_privs: " + os.strerror(ctypes.get_errno()))
call(ctypes.c_long(446), ctypes.c_int(ruleset), ctypes.c_uint32(0))
os.close(ruleset)
try:
    os.execvp(cmd[0], cmd)
except OSError as error:
    sys.stderr.write(cmd[0] + ": " + error.strerror + "\n")
    sys.exit(127)
"#;

/// Runs as root of a new user, mount and process namespace (and, without the network,
/// a network namespace), in the build's folder $1, then runs the build ($b/run) with
/// the main file $2 in a root of its own: a tmpfs holding only /usr and /etc (read
/// only), the /bin, /sbin and /lib links, the font cache, four /dev nodes and the
/// build's folder at /build, plus the folders after $2 at their own paths, written to
/// (Tectonic's cache), or read only when given as `ro:<path>`. No /proc, no /tmp, no home, nothing else of the workspace. The
/// environment is the one it was started with, which is the build's alone.
pub const JAIL: &str = r#"set -e
b=$1; main=$2; shift 2
r=$b/root
mkdir "$r"
mount -t tmpfs -o mode=755 obleth "$r"
for d in usr etc; do mkdir "$r/$d"; mount --rbind "/$d" "$r/$d"; mount -o remount,bind,ro "$r/$d" || :; done
for d in bin sbin lib lib64; do
  if [ -L "/$d" ]; then ln -s "$(readlink "/$d")" "$r/$d"
  elif [ -d "/$d" ]; then mkdir "$r/$d"; mount --rbind "/$d" "$r/$d"; mount -o remount,bind,ro "$r/$d" || :; fi
done
mkdir -p "$r/dev" "$r/build" "$r/var/cache/fontconfig"
if [ -d /var/cache/fontconfig ]; then
  mount --bind /var/cache/fontconfig "$r/var/cache/fontconfig"; mount -o remount,bind,ro "$r/var/cache/fontconfig" || :
fi
for n in null zero random urandom; do : > "$r/dev/$n"; mount --bind "/dev/$n" "$r/dev/$n"; done
mount --bind "$b" "$r/build"
for d in "$@"; do
  case $d in
    ro:*) d=${d#ro:}; mkdir -p "$r$d"; mount --rbind "$d" "$r$d"; mount -o remount,bind,ro "$r$d" || : ;;
    *) mkdir -p "$r$d"; mount --bind "$d" "$r$d" ;;
  esac
done
mount -o remount,ro "$r" || :
cd "$r"
exec /usr/sbin/chroot "$r" /bin/sh -c 'cd /build/src && exec /bin/sh /build/run "$1"' sh "$main"
"#;

/// Runs in the paper's build folder with the paper's files as a tar on standard input,
/// the main file as $1, the time limit in seconds as $2, and `unconfined` as $3 when
/// an administrator lets builds run where they cannot be confined. Each build gets a
/// fresh folder of its own, holding only the paper's files, and removes it when it
/// ends; what an earlier build left after its replica stopped goes once it is old.
/// What the paper's last build kept (TeX's and biber's caches in its home and
/// temporary folder, and its output after a build that worked) is moved in at the
/// start and back at the end, so one build at a time has it and the next is short.
/// Links are removed before TeX starts. The build (latexmk and everything it starts:
/// the engines, BibTeX, biber, makeindex; or Tectonic) runs with an environment of its
/// own, a home and temporary folder inside the build's folder, shell escape off,
/// (for TeX Live) no writing outside the sources and the output folder, its log
/// unwrapped, under the time limit, and confined by the first of these that works in
/// the pod: namespaces (JAIL), where it sees only the system's programs, TeX Live and
/// its folder, with no network for latexmk; Landlock (CONFINE), with the same reach;
/// neither, only when $3 allows it; otherwise it does not run (92). Prints a tar of
/// what it made: its exit code, what the build printed, the log, BibTeX's or biber's
/// notes and the PDF.
fn script(build: PaperBuild, engine: Engine) -> String {
    let (cache, cache_env, allow, bind, net) = match build {
        PaperBuild::Tectonic => (
            format!(" {CACHE}"),
            format!(" TECTONIC_CACHE_DIR={CACHE}"),
            format!(" {CACHE} tcp:443"),
            format!(" {CACHE}"),
            "",
        ),
        PaperBuild::Latexmk => (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            "n",
        ),
    };
    format!(
        r#"find . -mindepth 1 -maxdepth 1 ! -name 'build.*' ! -name kept -exec rm -rf {{}} +
find . -mindepth 1 -maxdepth 1 -name 'build.*' -mmin +{STALE_MINUTES} -exec rm -rf {{}} +
top=$PWD
b=$(mktemp -d "$top/build.XXXXXXXX") || exit 90
keep() {{
  if [ -d "$b/home" ]; then
    mkdir -p "$b/kept" && mv "$b/home" "$b/tmp" "$b/kept/"
    if [ "$(cat "$b/out/obleth-exit" 2>/dev/null)" = 0 ]; then rm -f "$b"/out/obleth*; mv "$b/out" "$b/kept/"; fi
    mv -T "$b/kept" "$top/kept" 2>/dev/null
  fi
  rm -rf "$b"
}}
trap 'cd "$top" && keep' EXIT
cd "$b" || exit 90
if mv -T "$top/kept" kept 2>/dev/null; then mv kept/* . 2>/dev/null; rm -rf kept; fi
rm -f out/obleth*
mkdir -p src out home tmp{cache} || exit 90
tar -x -C src --no-same-owner --no-same-permissions -f - || exit 91
find src -type l -exec rm -f {{}} +
cat > run <<'OBLETH_RUN'
exec {command}
OBLETH_RUN
cat > jail <<'OBLETH_JAIL'
{JAIL}OBLETH_JAIL
clean() {{ h=$1; shift; env -i PATH=/usr/local/bin:/usr/bin:/bin HOME="$h/home" TMPDIR="$h/tmp" LANG=C.UTF-8{cache_env} shell_escape=f openin_any=p openout_any=p max_print_line=10000 "$@"; }}
if clean /build unshare -Urm{net} -pf --kill-child /bin/sh -c 'mount -t tmpfs obleth "$1"' sh "$b/tmp" 2>/dev/null; then
  how="Confined: namespaces"
  clean /build timeout -k 5 "$2" unshare -Urm{net} -pf --kill-child /bin/sh "$b/jail" "$b" "$1"{bind} > out/obleth-output.txt 2>&1
elif py=$(command -v python3) && py=$(readlink -f -- "$py") && clean "$b" "$py" -I -S -c '{CONFINE}' "$b" -- /bin/true 2>/dev/null; then
  how="Confined: Landlock"
  (cd src && clean "$b" timeout -k 5 "$2" "$py" -I -S -c '{CONFINE}' "$b" "ro:${{py%/*/*}}"{allow} -- /bin/sh ../run "$1") > out/obleth-output.txt 2>&1
elif [ "$3" = unconfined ]; then
  how="Not confined: allowed by OBLETH_CHAT_PAPER_BUILD_UNCONFINED"
  (cd src && clean "$b" timeout -k 5 "$2" /bin/sh ../run "$1") > out/obleth-output.txt 2>&1
else
  how="Neither namespaces nor Landlock can keep this build to its own folder"
  : > out/obleth-output.txt
  (exit 92)
fi
code=$?
echo "$how" >> out/obleth-output.txt
echo $code > out/obleth-exit
cd out || exit 90
stem=${{1%.tex}}
pdf=
[ -f "$stem.pdf" ] && pdf=$stem.pdf
if [ -n "$pdf" ] && [ "$(wc -c < "$pdf")" -gt {MAX_PDF} ]; then rm -f "$pdf"; pdf=; : > obleth-too-large; fi
tail -c 2000000 "$stem.log" > obleth-log.txt 2>/dev/null || : > obleth-log.txt
tail -c 200000 "$stem.blg" > obleth-blg.txt 2>/dev/null || : > obleth-blg.txt
tail -c 1000000 obleth-output.txt > obleth-stdout.txt
set -- obleth-exit obleth-stdout.txt obleth-log.txt obleth-blg.txt
[ -f obleth-too-large ] && set -- "$@" obleth-too-large
if [ -n "$pdf" ]; then cp -f -- "$pdf" obleth.pdf && set -- "$@" obleth.pdf; fi
tar -c -f - -- "$@"
"#,
        command = command(build, engine)
    )
}

/// The person's pod, running the build script in the paper's build folder.
pub struct BuildPod<'a> {
    pub sandboxes: &'a Sandboxes,
    pub pod: &'a OwnPod,
    pub paper: Uuid,
    /// Whether the build may run where it cannot be confined.
    pub unconfined: bool,
}

impl Shell for BuildPod<'_> {
    async fn exec(
        &self,
        script: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        limit: usize,
    ) -> Result<Raw, String> {
        let dir = folder(self.paper);
        let script = format!("mkdir -p {dir} && cd {dir} || exit 1\n{script}");
        let mut argv = vec!["sh", "-c", script.as_str(), "sh"];
        argv.extend_from_slice(args);
        argv.push(if self.unconfined {
            "unconfined"
        } else {
            "confined"
        });
        // Sending the files gets a second for every MiB.
        let more = (stdin.map_or(0, <[u8]>::len) / (1024 * 1024)) as u64;
        let output = tokio::time::timeout(
            Duration::from_secs(BUILD_SECONDS + 60 + more),
            self.sandboxes.exec_pod(self.pod, &argv, stdin, limit),
        )
        .await
        .map_err(|_| "The build did not finish in time".to_string())?
        .map_err(|error| format!("Could not run the build in your workspace: {error:#}"))?;
        Ok(Raw {
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            code: output.exit_code,
            truncated: output.truncated,
        })
    }
}

/// The regular files of an uncompressed tar, by name.
pub fn untar(bytes: &[u8]) -> HashMap<String, Vec<u8>> {
    let mut files = HashMap::new();
    let mut at = 0;
    while at + 512 <= bytes.len() {
        let header = &bytes[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let text = |range: std::ops::Range<usize>| {
            let field = &header[range];
            let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
            String::from_utf8_lossy(&field[..end]).into_owned()
        };
        let size = usize::from_str_radix(text(124..136).trim(), 8).unwrap_or(0);
        let kind = header[156];
        let mut name = text(0..100);
        let prefix = text(345..500);
        if &header[257..262] == b"ustar" && !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        let start = at + 512;
        let end = start.saturating_add(size).min(bytes.len());
        if kind == b'0' || kind == 0 {
            files.insert(
                name.trim_start_matches("./").to_owned(),
                bytes[start..end].to_vec(),
            );
        }
        at = start + size.div_ceil(512) * 512;
    }
    files
}

/// How a build ended.
#[derive(Debug, Default)]
pub struct Outcome {
    pub ok: bool,
    pub duration_ms: i64,
    pub main_sha: Option<String>,
    /// Whether the person's unsaved text was over main.
    pub drafts: bool,
    pub pages: Option<i32>,
    pub log_tail: String,
    pub problems: Value,
    pub error: Option<String>,
    pub pdf: Option<Vec<u8>>,
}

impl Outcome {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            problems: json!([]),
            ..Default::default()
        }
    }
}

/// The last `n` characters of `text`, from a line start when one is near.
fn tail(text: &str, n: usize) -> String {
    let count = text.chars().count();
    if count <= n {
        return text.to_owned();
    }
    let cut: String = text.chars().skip(count - n).collect();
    match cut.find('\n') {
        Some(at) if at < 200 => cut[at + 1..].to_owned(),
        _ => cut,
    }
}

/// Whether `path` stays where it is put: relative, with no empty, `.` or `..` part.
fn inside(path: &str) -> bool {
    !path.is_empty()
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// What goes to the pod: the paper's folder on main with the person's drafts over
/// it, without links, as a tar of the folder's contents; with the main it came from,
/// whether drafts were in it, its .tex sources (path in the folder, text) and every
/// file's path in the project.
struct Input {
    tar: Vec<u8>,
    main: String,
    drafts: bool,
    sources: Vec<(String, String)>,
    files: Vec<String>,
}

/// What a build is of: main and the person's drafts as they were when they asked for
/// it. A build from before these were kept has no main, and takes main as it is.
#[derive(Debug, Clone, Default)]
pub struct Source {
    pub main: Option<String>,
    pub drafts: Vec<(String, String)>,
}

impl Source {
    fn from_row(main: Option<String>, drafts: Value) -> Self {
        let drafts = drafts
            .as_array()
            .map(|all| {
                all.iter()
                    .filter_map(|d| {
                        Some((
                            d.get("path")?.as_str()?.to_owned(),
                            d.get("content")?.as_str()?.to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self { main, drafts }
    }
}

/// Main and person `owner`'s drafts of `paper` as they are now, as (main, drafts).
const SOURCE_NOW: &str = "SELECT (SELECT c.main FROM project_papers pp JOIN project_code c ON c.project_id = pp.project_id WHERE pp.id = $1),
        COALESCE((SELECT jsonb_agg(jsonb_build_object('path', path, 'content', content) ORDER BY path)
                  FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2), '[]'::jsonb)";

/// Main and person `owner`'s drafts of `paper` as they are now.
pub async fn source_now(pool: &PgPool, paper: Uuid, owner: Uuid) -> Result<Source, ApiError> {
    let (main, drafts): (Option<String>, Value) = sqlx::query_as(SOURCE_NOW)
        .bind(paper)
        .bind(owner)
        .fetch_one(pool)
        .await?;
    Ok(Source::from_row(main, drafts))
}

/// What run `run` of `paper` for `owner` was asked to build.
pub async fn source_of(
    pool: &PgPool,
    paper: Uuid,
    owner: Uuid,
    run: Uuid,
) -> Result<Source, ApiError> {
    let row: Option<(Option<String>, Value)> = sqlx::query_as(
        "SELECT source_main, source_drafts FROM paper_builds WHERE paper_id = $1 AND owner_id = $2 AND run_id = $3",
    )
    .bind(paper)
    .bind(owner)
    .bind(run)
    .fetch_optional(pool)
    .await?;
    match row {
        Some((Some(main), drafts)) => Ok(Source::from_row(Some(main), drafts)),
        // From before builds kept what they were asked for.
        _ => source_now(pool, paper, owner).await,
    }
}

async fn prepare(pool: &PgPool, paper: &Paper, source: &Source) -> Result<Input, ApiError> {
    let mut db = pool.acquire().await?;
    let server = Repo::load(&mut db, paper.project_id).await?;
    drop(db);
    let main = match &source.main {
        Some(main) => server.resolve(main).await?.ok_or_else(|| {
            ApiError::bad(
                "The code this build was asked for is no longer in the project. Build again",
            )
        })?,
        None => server
            .main
            .clone()
            .ok_or_else(|| ApiError::bad("The project has no code yet"))?,
    };
    let drafts = &source.drafts;
    let edits: Vec<Edit> = drafts
        .iter()
        .filter(|(path, _)| write::within(&paper.folder, path).is_ok())
        .map(|(path, content)| Edit {
            path: path.clone(),
            content: Some(content.clone().into_bytes()),
        })
        .collect();
    let mut tree = server.tree_with(Some(&main), &edits).await?;
    let mut entries = server.files_under(&tree, &paper.folder).await?;
    // Links and submodules stay out of a build.
    let away: Vec<Edit> = entries
        .iter()
        .filter(|e| e.is_link() || e.kind == "commit")
        .map(|e| Edit {
            path: e.path.clone(),
            content: None,
        })
        .collect();
    if !away.is_empty() {
        let mut all = edits.clone();
        all.extend(away);
        tree = server.tree_with(Some(&main), &all).await?;
        entries = server.files_under(&tree, &paper.folder).await?;
    }
    // A name that would land outside the build's folder is refused.
    if let Some(entry) = entries.iter().find(|e| !inside(&e.path)) {
        return Err(ApiError::bad(format!(
            "{} cannot be built: its name leaves the paper's folder",
            entry.path
        )));
    }
    let total: i64 = entries.iter().filter_map(|e| e.size).sum();
    if total > MAX_INPUT {
        return Err(ApiError::bad(
            "The paper's folder holds more than 64 MB, which is more than a build takes",
        ));
    }
    let main_path = paper.main_path();
    if !entries.iter().any(|e| e.path == main_path && e.is_file()) {
        return Err(ApiError::bad(format!(
            "{main_path} is not in the project's code any more"
        )));
    }
    let strip = |path: &str| {
        if paper.folder.is_empty() {
            path.to_owned()
        } else {
            path[paper.folder.len() + 1..].to_owned()
        }
    };
    let mut sources = Vec::new();
    for entry in entries
        .iter()
        .filter(|e| e.is_file() && write::extension(&e.path) == "tex")
        .filter(|e| e.size.unwrap_or(0) <= write::MAX_TEXT as i64)
        .take(100)
    {
        let out = server
            .git(&["cat-file", "blob", &entry.sha])
            .await?
            .check("read")?;
        sources.push((strip(&entry.path), out.text()));
    }
    // The main file chooses the engine, so it is read even past the first hundred.
    if !sources.iter().any(|(path, _)| *path == paper.main_file) {
        if let Some(entry) = entries.iter().find(|e| e.path == main_path) {
            let out = server
                .git(&["cat-file", "blob", &entry.sha])
                .await?
                .check("read")?;
            sources.push((paper.main_file.clone(), out.text()));
        }
    }
    let subtree = if paper.folder.is_empty() {
        tree.clone()
    } else {
        server
            .git(&["rev-parse", &format!("{tree}:{}", paper.folder)])
            .await?
            .check("read")?
            .text()
            .trim()
            .to_owned()
    };
    let tar = server
        .git(&["archive", "--format=tar", &subtree])
        .await?
        .check("package")?
        .stdout;
    Ok(Input {
        tar,
        main,
        drafts: !edits.is_empty(),
        sources,
        files: entries.iter().map(|e| e.path.clone()).collect(),
    })
}

/// Builds `paper` for `owner` as it is now in `sh` (their pod, or a stand-in in tests).
pub async fn execute(
    pool: &PgPool,
    paper: &Paper,
    owner: Uuid,
    build: PaperBuild,
    sh: &impl Shell,
) -> Outcome {
    match source_now(pool, paper.id, owner).await {
        Ok(source) => execute_source(pool, paper, &source, build, sh).await,
        Err(error) => Outcome::failed(error.1),
    }
}

/// Builds run `run` of `paper` for `owner` in `sh`: what they asked for when they did.
pub async fn execute_run(
    pool: &PgPool,
    paper: &Paper,
    owner: Uuid,
    run: Uuid,
    build: PaperBuild,
    sh: &impl Shell,
) -> Outcome {
    match source_of(pool, paper.id, owner, run).await {
        Ok(source) => execute_source(pool, paper, &source, build, sh).await,
        Err(error) => Outcome::failed(error.1),
    }
}

async fn execute_source(
    pool: &PgPool,
    paper: &Paper,
    source: &Source,
    build: PaperBuild,
    sh: &impl Shell,
) -> Outcome {
    let started = Instant::now();
    let input = match prepare(pool, paper, source).await {
        Ok(input) => input,
        Err(error) => return Outcome::failed(error.1),
    };
    let seconds = BUILD_SECONDS.to_string();
    let engine = input
        .sources
        .iter()
        .find(|(path, _)| *path == paper.main_file)
        .map_or(Engine::PdfLatex, |(_, text)| self::engine(text));
    let raw = sh
        .exec(
            &script(build, engine),
            &[&paper.main_file, &seconds],
            Some(&input.tar),
            MAX_PDF + 4 * 1024 * 1024,
        )
        .await;
    let (mut outcome, mut problems) = read_result(raw, build);
    outcome.duration_ms = started.elapsed().as_millis() as i64;
    outcome.main_sha = Some(input.main);
    outcome.drafts = input.drafts;
    // Problems name files as TeX does, from the paper's folder. A citation's or a
    // label's is found in the sources; the editor wants each one's place in the
    // project, when it is the paper's own file.
    log::place(&mut problems, &input.sources, &paper.main_file);
    outcome.problems = json!(problems
        .iter()
        .map(|p| {
            let path = p
                .file
                .as_deref()
                .map(|f| super::join(&paper.folder, f))
                .filter(|path| input.files.contains(path));
            json!({"file": p.file, "path": path, "line": p.line, "severity": p.severity, "message": p.message})
        })
        .collect::<Vec<_>>());
    outcome
}

/// Reads what the build script sent back.
fn read_result(raw: Result<Raw, String>, build: PaperBuild) -> (Outcome, Vec<log::Problem>) {
    let raw = match raw {
        Ok(raw) => raw,
        Err(error) => return (Outcome::failed(error), Vec::new()),
    };
    match raw.code {
        Some(0) => {}
        Some(90 | 91) => {
            let error = format!(
                "Could not put the paper's files in your workspace: {}",
                raw.stderr.trim().chars().take(300).collect::<String>()
            );
            return (Outcome::failed(error), Vec::new());
        }
        _ => {
            let error = format!(
                "The build could not run in your workspace: {}",
                raw.stderr.trim().chars().take(300).collect::<String>()
            );
            return (Outcome::failed(error), Vec::new());
        }
    }
    if raw.truncated {
        let error = "The build sent back more than a PDF of 32 MiB";
        return (Outcome::failed(error), Vec::new());
    }
    let files = untar(&raw.stdout);
    let text = |name: &str| {
        files
            .get(name)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    };
    let exit: Option<i32> = text("obleth-exit").trim().parse().ok();
    let stdout = text("obleth-stdout.txt");
    let tex_log = text("obleth-log.txt");
    let blg = text("obleth-blg.txt");
    let problems = log::parse(&stdout, &tex_log, &blg);
    let pdf = files.get("obleth.pdf").cloned();
    let mut log_tail = tail(&tex_log, LOG_KEPT / 2);
    if !stdout.trim().is_empty() {
        log_tail.push_str("\n\n");
        log_tail.push_str(&tail(&stdout, LOG_KEPT / 2 - 2));
    }
    let log_tail = tail(&log_tail, LOG_KEPT);
    let error = match exit {
        Some(0) if pdf.is_some() => None,
        Some(0) if files.contains_key("obleth-too-large") => {
            Some("The PDF is larger than 32 MiB, so it was not kept".to_owned())
        }
        Some(0) => Some("The build made no PDF".to_owned()),
        Some(124 | 137) => Some(format!(
            "The build took longer than {} minutes and was stopped",
            BUILD_SECONDS / 60
        )),
        Some(92) => Some("Your workspace cannot keep a build to the paper's own files, so the build did not run. It needs either user namespaces or Landlock where workspaces run; an administrator can turn one on".to_owned()),
        Some(126 | 127) => Some(match build {
            PaperBuild::Latexmk => "TeX Live is not in your workspace. Building needs this release's workspace image, or one of the site's own with TeX Live",
            PaperBuild::Tectonic => "Tectonic is not in your workspace. Building with Tectonic needs a workspace image that carries it",
        }
        .to_owned()),
        _ if problems.iter().any(|p| p.severity == "error") => None,
        _ => Some("The build failed. Its log says why".to_owned()),
    };
    let ok = exit == Some(0) && pdf.is_some();
    let outcome = Outcome {
        ok,
        pages: log::pages(&tex_log),
        log_tail,
        problems: json!([]),
        error: if ok { None } else { error },
        pdf: if ok { pdf } else { None },
        ..Default::default()
    };
    (outcome, problems)
}

/// What a request for a build did.
#[derive(Debug, PartialEq, Eq)]
pub enum Requested {
    /// The build runs now, as run `run`.
    Started { run: Uuid },
    /// Another build of the person's runs; this one waits for it, after the builds of
    /// their other papers that waited before. A paper waits once: asking again keeps
    /// its place.
    Waiting,
}

/// Holds person `owner`'s build turn for the rest of the transaction.
async fn lock_owner(tx: &mut sqlx::PgConnection, owner: Uuid) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('paper-build:' || $1::text))")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Marks `paper`'s build for `owner` running as a new run of what they asked for:
/// main `source_main` with drafts `source_drafts`.
async fn begin(
    tx: &mut sqlx::PgConnection,
    paper: Uuid,
    owner: Uuid,
    source_main: Option<String>,
    source_drafts: Value,
) -> Result<Uuid, ApiError> {
    let run = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO paper_builds (paper_id, owner_id, status, run_id, started_at, claimed_until, source_main, source_drafts)
         VALUES ($1,$2,'running',$3,NOW(),NOW() + make_interval(secs => $4),$5,$6)
         ON CONFLICT (paper_id, owner_id) DO UPDATE SET status = 'running', run_id = $3, started_at = NOW(),
             claimed_until = NOW() + make_interval(secs => $4), source_main = $5, source_drafts = $6",
    )
    .bind(paper)
    .bind(owner)
    .bind(run)
    .bind(CLAIM_SECONDS as f64)
    .bind(source_main)
    .bind(source_drafts)
    .execute(&mut *tx)
    .await?;
    Ok(run)
}

/// Extends the claim of run `run` of `paper` for `owner` while it is that build's
/// running run; false once it is not.
pub async fn renew(pool: &PgPool, paper: Uuid, owner: Uuid, run: Uuid) -> Result<bool, ApiError> {
    let renewed = sqlx::query(
        "UPDATE paper_builds SET claimed_until = NOW() + make_interval(secs => $4)
         WHERE paper_id = $1 AND owner_id = $2 AND run_id = $3 AND status = 'running'",
    )
    .bind(paper)
    .bind(owner)
    .bind(run)
    .bind(CLAIM_SECONDS as f64)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(renewed == 1)
}

/// Asks for a build of `paper` by `owner`: it starts when none of theirs runs, and
/// otherwise waits, once for each paper.
pub async fn request(pool: &PgPool, paper: Uuid, owner: Uuid) -> Result<Requested, ApiError> {
    let mut tx = pool.begin().await?;
    lock_owner(&mut tx, owner).await?;
    // A run still marked running past its claim stopped with its replica.
    sqlx::query(
        "UPDATE paper_builds SET status = 'failed', claimed_until = NULL, finished_at = NOW(),
             error = 'The build stopped when Chat restarted. Build again'
         WHERE owner_id = $1 AND status = 'running' AND claimed_until < NOW()",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    let running: Option<Uuid> = sqlx::query_scalar(
        "SELECT paper_id FROM paper_builds WHERE owner_id = $1 AND status = 'running'",
    )
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?;
    // The build is of main and the person's drafts as they are now, when they ask.
    let (main, drafts): (Option<String>, Value) = sqlx::query_as(SOURCE_NOW)
        .bind(paper)
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
    let requested = if running.is_some() {
        // Asking again keeps the paper's place and builds what is there now.
        sqlx::query(
            "INSERT INTO paper_build_queue (owner_id, paper_id, requested_at, source_main, source_drafts)
             VALUES ($1,$2,NOW(),$3,$4)
             ON CONFLICT (owner_id, paper_id) DO UPDATE SET source_main = $3, source_drafts = $4",
        )
        .bind(owner)
        .bind(paper)
        .bind(&main)
        .bind(&drafts)
        .execute(&mut *tx)
        .await?;
        Requested::Waiting
    } else {
        sqlx::query("DELETE FROM paper_build_queue WHERE owner_id = $1 AND paper_id = $2")
            .bind(owner)
            .bind(paper)
            .execute(&mut *tx)
            .await?;
        Requested::Started {
            run: begin(&mut tx, paper, owner, main, drafts).await?,
        }
    };
    tx.commit().await?;
    Ok(requested)
}

/// Records how run `run` of `paper` for `owner` ended, when it is still that build's
/// run, keeping its PDF; then starts the person's waiting build, if any, and returns
/// it as (paper, run).
pub async fn finish(
    pool: &PgPool,
    files: &Files,
    paper: Uuid,
    owner: Uuid,
    run: Uuid,
    outcome: Outcome,
) -> Result<Option<(Uuid, Uuid)>, ApiError> {
    let pdf_id = Uuid::new_v4();
    let placed = match &outcome.pdf {
        Some(bytes) => Some(
            files
                .place(
                    format!("papers/{paper}/{pdf_id}"),
                    bytes.clone(),
                    "application/pdf",
                )
                .await?,
        ),
        None => None,
    };
    let mut tx = pool.begin().await?;
    lock_owner(&mut tx, owner).await?;
    let current: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT pdf_id FROM paper_builds WHERE paper_id = $1 AND owner_id = $2 AND run_id = $3 AND status = 'running' FOR UPDATE",
    )
    .bind(paper)
    .bind(owner)
    .bind(run)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(previous) = current else {
        // Another run took its place; what this one made is not kept.
        tx.commit().await?;
        if let Some(placed) = &placed {
            files.discard(placed).await;
        }
        return Ok(None);
    };
    let mut kept = previous;
    if let (Some(placed), Some(bytes)) = (&placed, &outcome.pdf) {
        sqlx::query(
            "INSERT INTO paper_pdfs (id, paper_id, data, object_key, bytes, pages, main_sha, built_by, log_tail) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(pdf_id)
        .bind(paper)
        .bind(&placed.data)
        .bind(&placed.key)
        .bind(bytes.len() as i32)
        .bind(outcome.pages)
        .bind(&outcome.main_sha)
        .bind(owner)
        .bind(&outcome.log_tail)
        .execute(&mut *tx)
        .await?;
        kept = Some(pdf_id);
        if !outcome.drafts && outcome.main_sha.is_some() {
            // Two people's builds finish in any order: the paper's row is locked first,
            // so the check below sees the other's, and a build of an older main than
            // the published PDF's does not replace it.
            sqlx::query("SELECT 1 FROM project_papers WHERE id = $1 FOR UPDATE")
                .bind(paper)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE project_papers pp SET main_pdf_id = $2 WHERE pp.id = $1 AND NOT EXISTS (
                     SELECT 1 FROM paper_pdfs f
                     JOIN project_code_tips shown ON shown.project_id = pp.project_id AND shown.tip = f.main_sha
                     JOIN project_code_tips built ON built.project_id = pp.project_id AND built.tip = $3
                     WHERE f.id = pp.main_pdf_id AND shown.commits > built.commits)",
            )
            .bind(paper)
            .bind(pdf_id)
            .bind(&outcome.main_sha)
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query(
        "UPDATE paper_builds SET status = $4, claimed_until = NULL, finished_at = NOW(), duration_ms = $5,
             main_sha = $6, drafts = $7, pages = $8, log_tail = $9, problems = $10, error = $11, pdf_id = $12,
             source_drafts = '[]'
         WHERE paper_id = $1 AND owner_id = $2 AND run_id = $3",
    )
    .bind(paper)
    .bind(owner)
    .bind(run)
    .bind(if outcome.ok { "done" } else { "failed" })
    .bind(outcome.duration_ms.min(i32::MAX as i64) as i32)
    .bind(&outcome.main_sha)
    .bind(outcome.drafts)
    .bind(if outcome.ok { outcome.pages } else { None })
    .bind(&outcome.log_tail)
    .bind(&outcome.problems)
    .bind(outcome.error.as_ref().map(|e| e.chars().take(500).collect::<String>()))
    .bind(kept)
    .execute(&mut *tx)
    .await?;
    // The PDF this build replaced goes, unless it is the PDF of main.
    if let Some(old) = previous.filter(|old| Some(*old) != kept) {
        sqlx::query(
            "DELETE FROM paper_pdfs WHERE id = $1
               AND NOT EXISTS (SELECT 1 FROM project_papers WHERE main_pdf_id = $1)
               AND NOT EXISTS (SELECT 1 FROM paper_builds WHERE pdf_id = $1)",
        )
        .bind(old)
        .execute(&mut *tx)
        .await?;
    }
    // And so do older PDFs of main nobody's build still shows.
    sqlx::query(
        "DELETE FROM paper_pdfs WHERE paper_id = $1 AND id <> $2
           AND NOT EXISTS (SELECT 1 FROM project_papers WHERE main_pdf_id = paper_pdfs.id)
           AND NOT EXISTS (SELECT 1 FROM paper_builds WHERE pdf_id = paper_pdfs.id)",
    )
    .bind(paper)
    .bind(kept.unwrap_or(Uuid::nil()))
    .execute(&mut *tx)
    .await?;
    let waiting: Option<(Uuid, Option<String>, Value)> = sqlx::query_as(
        "DELETE FROM paper_build_queue WHERE (owner_id, paper_id) =
                 (SELECT owner_id, paper_id FROM paper_build_queue WHERE owner_id = $1
                  ORDER BY requested_at, paper_id LIMIT 1)
             RETURNING paper_id, source_main, source_drafts",
    )
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?;
    let next = match waiting {
        // One that waited from before builds kept their source takes main as it is.
        Some((next, None, _)) => {
            let (main, drafts): (Option<String>, Value) = sqlx::query_as(SOURCE_NOW)
                .bind(next)
                .bind(owner)
                .fetch_one(&mut *tx)
                .await?;
            Some((next, begin(&mut tx, next, owner, main, drafts).await?))
        }
        Some((next, main, drafts)) => {
            Some((next, begin(&mut tx, next, owner, main, drafts).await?))
        }
        None => None,
    };
    tx.commit().await?;
    Ok(next)
}

/// The paper, when person `owner` may still use its project.
async fn paper_for(pool: &PgPool, owner: Uuid, paper: Uuid) -> Result<Paper, ApiError> {
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM project_papers WHERE id = $1")
        .bind(paper)
        .fetch_optional(pool)
        .await?
        .ok_or_else(ApiError::not_found)?;
    paper_of(pool, owner, project, paper).await
}

/// One build in the person's pod.
async fn in_pod(
    s: &AppState,
    sandboxes: &Sandboxes,
    owner: Uuid,
    paper: Uuid,
    run: Uuid,
) -> Outcome {
    let pool = &s.store.pool;
    let paper = match paper_for(pool, owner, paper).await {
        Ok(paper) => paper,
        Err(error) => return Outcome::failed(error.1),
    };
    match sandboxes.owner_allowed(owner).await {
        Ok(true) => {}
        Ok(false) => return Outcome::failed("Workspaces are not available to you any more"),
        Err(error) => return Outcome::failed(error.1),
    }
    let pod = match sandboxes.own_pod(owner).await {
        Ok(pod) => pod,
        Err(error) => return Outcome::failed(error.1),
    };
    if sandboxes.pod_full(&pod) {
        return Outcome::failed(
            "Your workspace is full. Delete files or workspaces you no longer need, then build again",
        );
    }
    let shell = BuildPod {
        sandboxes,
        pod: &pod,
        paper: paper.id,
        unconfined: s.paper_build_unconfined,
    };
    let outcome = execute_run(pool, &paper, owner, run, s.paper_build, &shell).await;
    sandboxes.touch_pod(&pod).await;
    outcome
}

/// Runs the build, then each one the person asked for meanwhile, on this replica.
fn spawn(s: AppState, sandboxes: Sandboxes, owner: Uuid, paper: Uuid, run: Uuid) {
    tokio::spawn(async move {
        let mut next = Some((paper, run));
        while let Some((paper, run)) = next.take() {
            // The claim lasts while the build does, however long the pod takes to start.
            let keep = tokio::spawn({
                let pool = s.store.pool.clone();
                async move {
                    loop {
                        tokio::time::sleep(RENEW).await;
                        match renew(&pool, paper, owner, run).await {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(error) => {
                                tracing::warn!(%paper, "could not renew a paper build's claim: {}", error.1)
                            }
                        }
                    }
                }
            });
            let outcome = in_pod(&s, &sandboxes, owner, paper, run).await;
            let finished = finish(&s.store.pool, &s.store.files, paper, owner, run, outcome).await;
            keep.abort();
            match finished {
                Ok(following) => next = following,
                Err(error) => {
                    tracing::warn!(%paper, "could not record a paper's build: {}", error.1)
                }
            }
        }
    });
}

/// Whether person `user` may build here, and why not.
pub fn can_build(s: &AppState, user: &Identity) -> Result<Sandboxes, String> {
    match &s.sandboxes {
        None => Err("Building runs in your own workspace, and this server has no workspaces. You can still write, save and comment, and read the PDF of main when someone builds it.".into()),
        Some(sb) if !sb.allowed(user) => Err("Building runs in your own workspace, and workspaces here are for administrators. You can still write, save and comment, and read the PDF of main when someone builds it.".into()),
        Some(sb) => Ok(sb.clone()),
    }
}

#[derive(FromRow)]
struct BuildRow {
    status: String,
    started_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    duration_ms: Option<i32>,
    main_sha: Option<String>,
    drafts: bool,
    pages: Option<i32>,
    log_tail: String,
    problems: Value,
    error: Option<String>,
    pdf_id: Option<Uuid>,
    pdf_at: Option<DateTime<Utc>>,
    stale: bool,
}

/// The paper's PDF of main: its size, pages, the main it was built from, who built it,
/// when, and the end of its build's log.
type MainPdf = (
    i32,
    Option<i32>,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
    String,
);

/// The person's build of the paper, whether one of theirs waits, the paper's PDF of
/// main, and whether they may build.
pub async fn state_json(s: &AppState, user: &Identity, paper: &Paper) -> Result<Value, ApiError> {
    let pool = &s.store.pool;
    let row: Option<BuildRow> = sqlx::query_as(
        "SELECT b.status, b.started_at, b.finished_at, b.duration_ms, b.main_sha, b.drafts, b.pages, b.log_tail,
                b.problems, b.error, b.pdf_id, f.created_at AS pdf_at,
                (b.status = 'running' AND b.claimed_until < NOW()) AS stale
         FROM paper_builds b LEFT JOIN paper_pdfs f ON f.id = b.pdf_id
         WHERE b.paper_id = $1 AND b.owner_id = $2",
    )
    .bind(paper.id)
    .bind(user.id)
    .fetch_optional(pool)
    .await?;
    // A build waits behind one that runs. Left behind by a run that stopped with its
    // replica, it does not show as waiting: Build is offered and starts it.
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM paper_build_queue WHERE owner_id = $1 AND paper_id = $2)
            AND EXISTS (SELECT 1 FROM paper_builds WHERE owner_id = $1 AND status = 'running' AND claimed_until > NOW())",
    )
    .bind(user.id)
    .bind(paper.id)
    .fetch_one(pool)
    .await?;
    let running_other: Option<String> = sqlx::query_scalar(
        "SELECT pp.title FROM paper_builds b JOIN project_papers pp ON pp.id = b.paper_id
         WHERE b.owner_id = $1 AND b.status = 'running' AND b.paper_id <> $2 AND b.claimed_until > NOW()",
    )
    .bind(user.id)
    .bind(paper.id)
    .fetch_optional(pool)
    .await?;
    let build = row.map(|b| {
        json!({
            "status": if b.stale { "failed" } else { b.status.as_str() },
            "waiting": waiting,
            "startedAt": b.started_at,
            "finishedAt": b.finished_at,
            "durationMs": b.duration_ms,
            "mainSha": b.main_sha,
            "drafts": b.drafts,
            "pages": b.pages,
            "logTail": b.log_tail,
            "problems": b.problems,
            "error": if b.stale { Some("The build stopped when Chat restarted. Build again".to_owned()) } else { b.error },
            "pdf": b.pdf_id.is_some(),
            "pdfAt": b.pdf_at,
        })
    });
    let build = match (build, waiting) {
        (None, true) => {
            Some(json!({"status": "waiting", "waiting": true, "problems": [], "pdf": false}))
        }
        (build, _) => build,
    };
    let main_pdf: Option<MainPdf> = sqlx::query_as(
        "SELECT f.bytes, f.pages, f.main_sha, COALESCE(NULLIF(u.display_name, ''), u.username), f.created_at, f.log_tail
         FROM project_papers pp JOIN paper_pdfs f ON f.id = pp.main_pdf_id LEFT JOIN users u ON u.id = f.built_by
         WHERE pp.id = $1",
    )
    .bind(paper.id)
    .fetch_optional(pool)
    .await?;
    let can = can_build(s, user);
    Ok(json!({
        "build": build,
        "runningOther": running_other,
        "mainPdf": main_pdf.map(|(bytes, pages, sha, by, at, log)| json!({"bytes": bytes, "pages": pages, "mainSha": sha, "builtBy": by, "builtAt": at, "logTail": log})),
        "canBuild": {"ok": can.is_ok(), "reason": can.err()},
    }))
}

pub async fn state_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let paper = paper_of(&s.store.pool, user.id, project, id).await?;
    Ok(Json(state_json(&s, &user, &paper).await?))
}

/// Build: in the person's own workspace, now or once their running build ends.
pub async fn start_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let sandboxes = can_build(&s, &user).map_err(ApiError::denied)?;
    if let Requested::Started { run } = request(pool, paper.id, user.id).await? {
        spawn(s.clone(), sandboxes, user.id, paper.id, run);
    }
    Ok(Json(state_json(&s, &user, &paper).await?))
}

#[derive(Deserialize)]
pub struct PdfQuery {
    /// mine (the person's last build) or main (the paper's PDF of main, the default).
    build: Option<String>,
    /// Set to download rather than show.
    download: Option<bool>,
}

/// A safe file name from a paper's title.
fn pdf_name(title: &str) -> String {
    let mut name = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            name.push(c.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
        if name.len() >= 80 {
            break;
        }
    }
    let name = name.trim_end_matches('-');
    format!("{}.pdf", if name.is_empty() { "paper" } else { name })
}

/// A built PDF, to people who may see the project: the person's own last build, or
/// the PDF of main. Served as a PDF, with the hardening of other stored files.
pub async fn pdf_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<PdfQuery>,
) -> Result<Response, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let row: Option<(Option<Vec<u8>>, Option<String>)> = match q.build.as_deref() {
        Some("mine") => {
            sqlx::query_as(
                "SELECT f.data, f.object_key FROM paper_builds b JOIN paper_pdfs f ON f.id = b.pdf_id
                 WHERE b.paper_id = $1 AND b.owner_id = $2",
            )
            .bind(paper.id)
            .bind(user.id)
            .fetch_optional(pool)
            .await?
        }
        None | Some("main") => {
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT f.data, f.object_key FROM project_papers pp JOIN paper_pdfs f ON f.id = pp.main_pdf_id
                 JOIN projects p ON p.id = pp.project_id WHERE pp.id = $2 AND {VISIBLE}"
            )))
            .bind(user.id)
            .bind(paper.id)
            .fetch_optional(pool)
            .await?
        }
        Some(_) => return Err(ApiError::bad("Ask for build=mine or build=main")),
    };
    let (data, key) = row.ok_or_else(ApiError::not_found)?;
    let body: Body = s.store.files.body(data, key, MAX_PDF).await?;
    let mut response = Response::new(body);
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/pdf"),
    );
    let disposition = format!(
        "{}; filename=\"{}\"",
        if q.download == Some(true) {
            "attachment"
        } else {
            "inline"
        },
        pdf_name(&paper.title)
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(|_| ApiError::internal())?,
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        "content-security-policy",
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in files {
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            let size = format!("{:011o}\0", data.len());
            header[124..136].copy_from_slice(size.as_bytes());
            header[156] = b'0';
            header[257..263].copy_from_slice(b"ustar\0");
            out.extend_from_slice(&header);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.extend_from_slice(&[0u8; 1024]);
        out
    }

    #[test]
    fn a_tar_from_the_pod_is_read_by_name() {
        let bytes = tar_of(&[("obleth-exit", b"0\n"), ("obleth.pdf", b"%PDF-1.5 body")]);
        let files = untar(&bytes);
        assert_eq!(files["obleth-exit"], b"0\n");
        assert_eq!(files["obleth.pdf"], b"%PDF-1.5 body");
    }

    #[test]
    fn what_the_build_sends_back_becomes_its_outcome() {
        let raw = |files: &[(&str, &[u8])]| {
            Ok(Raw {
                stdout: tar_of(files),
                stderr: String::new(),
                code: Some(0),
                truncated: false,
            })
        };
        let (done, problems) = read_result(
            raw(&[
                ("obleth-exit", b"0"),
                (
                    "obleth-log.txt",
                    b"Output written on main.xdv (8 pages, 1 bytes).\n",
                ),
                ("obleth.pdf", b"%PDF"),
            ]),
            PaperBuild::Tectonic,
        );
        assert!(done.ok && done.error.is_none() && problems.is_empty());
        assert_eq!(done.pages, Some(8));
        let (failed, problems) = read_result(
            raw(&[
                ("obleth-exit", b"1"),
                ("obleth-stdout.txt", include_bytes!("testdata/error.stdout")),
            ]),
            PaperBuild::Tectonic,
        );
        assert!(!failed.ok && failed.pdf.is_none());
        // The problem says why; no general error over it.
        assert_eq!(failed.error, None);
        assert_eq!(problems[0].line, Some(23));
        let (slow, _) = read_result(raw(&[("obleth-exit", b"124")]), PaperBuild::Tectonic);
        assert_eq!(
            slow.error.as_deref(),
            Some("The build took longer than 5 minutes and was stopped")
        );
        let (missing, _) = read_result(raw(&[("obleth-exit", b"127")]), PaperBuild::Tectonic);
        assert!(missing.error.unwrap().contains("workspace image"));
        let (missing, _) = read_result(raw(&[("obleth-exit", b"127")]), PaperBuild::Latexmk);
        assert!(missing
            .error
            .unwrap()
            .starts_with("TeX Live is not in your workspace"));
        // A build stopped at its time limit keeps what it printed for the reader.
        let (slow, problems) = read_result(
            raw(&[
                ("obleth-exit", b"124"),
                (
                    "obleth-stdout.txt",
                    include_bytes!("testdata/latexmk-timeout.stdout"),
                ),
            ]),
            PaperBuild::Latexmk,
        );
        assert!(slow.error.unwrap().contains("was stopped") && problems.is_empty());
        assert!(slow.log_tail.contains("Caught a SIGTERM"));
        // A pod that cannot confine the build says so.
        let (open, _) = read_result(raw(&[("obleth-exit", b"92")]), PaperBuild::Latexmk);
        assert!(open.error.unwrap().contains("Landlock"));
        let (big, _) = read_result(
            raw(&[("obleth-exit", b"0"), ("obleth-too-large", b"")]),
            PaperBuild::Tectonic,
        );
        assert!(big.error.unwrap().contains("32 MiB"));
    }

    #[test]
    fn the_command_turns_shell_escape_off() {
        assert!(command(PaperBuild::Tectonic, Engine::PdfLatex).contains("--untrusted"));
        let latexmk = command(PaperBuild::Latexmk, Engine::PdfLatex);
        assert!(latexmk.starts_with("latexmk -norc ") && latexmk.contains(" -pdf "));
        assert!(latexmk.contains("-no-shell-escape") && latexmk.contains("$max_repeat=5"));
        assert!(command(PaperBuild::Latexmk, Engine::XeLatex).contains(" -pdfxe "));
        assert!(command(PaperBuild::Latexmk, Engine::LuaLatex).contains(" -pdflua "));
        let tectonic = script(PaperBuild::Tectonic, Engine::PdfLatex);
        assert!(
            tectonic.contains("env -i ")
                && tectonic.contains("TECTONIC_CACHE_DIR=/workspace/.cache/tectonic")
        );
        assert!(tectonic.contains(" /workspace/.cache/tectonic tcp:443 -- /bin/sh ../run "));
        assert!(tectonic.contains("exec tectonic --untrusted "));
        // Tectonic keeps the network, to fetch packages, and writes its cache.
        assert!(tectonic.contains("unshare -Urm -pf --kill-child /bin/sh \"$b/jail\" \"$b\" \"$1\" /workspace/.cache/tectonic "));
        let latexmk = script(PaperBuild::Latexmk, Engine::PdfLatex);
        assert!(latexmk.contains("shell_escape=f openin_any=p openout_any=p"));
        assert!(!latexmk.contains("tectonic"));
        // Every build runs confined, by namespaces without the network, else by
        // Landlock, else only where an administrator allows it; from a fresh folder.
        assert!(latexmk.contains("exec latexmk -norc "));
        assert!(latexmk.contains("timeout -k 5 \"$2\" unshare -Urmn -pf --kill-child /bin/sh \"$b/jail\" \"$b\" \"$1\" >"));
        assert!(latexmk.contains(&format!(
            "\"$py\" -I -S -c '{CONFINE}' \"$b\" \"ro:${{py%/*/*}}\" -- /bin/sh ../run "
        )));
        assert!(latexmk.contains("elif [ \"$3\" = unconfined ]; then"));
        assert!(latexmk.contains("(exit 92)"));
        assert!(!CONFINE.contains('\'') && !JAIL.contains("proc"));
        assert!(
            latexmk.contains("mktemp -d") && latexmk.contains("trap 'cd \"$top\" && keep' EXIT")
        );
        assert!(folder(Uuid::nil()).starts_with("/workspace/.obleth-papers/"));
    }

    /// The build script where neither namespaces nor Landlock work: it does not build,
    /// unless an administrator lets it, and then says it was not confined.
    #[test]
    fn a_build_that_cannot_be_confined_runs_only_when_allowed() {
        let script = script(PaperBuild::Latexmk, Engine::PdfLatex)
            .replace(
                "if clean /build unshare",
                "if false && clean /build unshare",
            )
            .replace("elif py=", "elif false && py=");
        let run = |allowed: &str| {
            use std::io::Write;
            let dir = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new("sh")
                .args(["-c", &script, "sh", "main.tex", "10", allowed])
                .current_dir(dir.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let sources = tempfile::tempdir().unwrap();
            std::fs::write(sources.path().join("main.tex"), "\\documentclass{article}").unwrap();
            let tar = std::process::Command::new("tar")
                .args(["-c", "-f", "-", "-C"])
                .arg(sources.path())
                .arg("main.tex")
                .output()
                .unwrap()
                .stdout;
            child.stdin.take().unwrap().write_all(&tar).unwrap();
            let out = child.wait_with_output().unwrap();
            let files = untar(&out.stdout);
            let text = |name: &str| String::from_utf8_lossy(&files[name]).trim().to_owned();
            (text("obleth-exit"), text("obleth-stdout.txt"))
        };
        let (exit, said) = run("confined");
        assert_eq!(exit, "92");
        assert!(
            said.ends_with("Neither namespaces nor Landlock can keep this build to its own folder"),
            "{said}"
        );
        let (exit, said) = run("unconfined");
        assert_ne!(exit, "92");
        assert!(
            said.ends_with("Not confined: allowed by OBLETH_CHAT_PAPER_BUILD_UNCONFINED"),
            "{said}"
        );
    }

    /// The namespace root run as the build runs it, with a command in place of TeX.
    /// Where unprivileged namespaces work, the command sees the system's programs and
    /// its folder and nothing else; where they do not, the build takes another way.
    #[test]
    fn a_build_in_namespaces_sees_only_the_system_and_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let b = root.path().join("build");
        std::fs::create_dir_all(b.join("src")).unwrap();
        std::fs::write(root.path().join("private.txt"), "PRIVATE").unwrap();
        std::fs::write(b.join("src/paper.tex"), "PAPER").unwrap();
        let probe = std::process::Command::new("unshare")
            .args(["-Urmn", "-pf", "--kill-child", "/bin/sh", "-c"])
            .arg("mount -t tmpfs obleth \"$1\"")
            .arg("sh")
            .arg(&b)
            .output();
        if !probe.is_ok_and(|out| out.status.success()) {
            return;
        }
        std::fs::write(
            b.join("run"),
            "cat paper.tex; echo; cat ../../private.txt || echo no-private; \
             ls /proc >/dev/null 2>&1 || echo no-proc; ls /workspace >/dev/null 2>&1 || echo no-workspace; \
             echo x > /usr/x 2>/dev/null || echo no-usr; echo x > /x 2>/dev/null || echo no-root; \
             echo x > made.txt && echo made; ls /\n",
        )
        .unwrap();
        let out = std::process::Command::new("unshare")
            .args(["-Urmn", "-pf", "--kill-child", "/bin/sh", "-c", JAIL, "sh"])
            .arg(&b)
            .arg("main.tex")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        for line in [
            "PAPER",
            "no-private",
            "no-proc",
            "no-workspace",
            "no-usr",
            "no-root",
            "made",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}: {text}");
        }
        assert!(!text.contains("PRIVATE"));
        assert!(b.join("src/made.txt").exists());
        assert!(!root.path().join("x").exists());
    }

    #[test]
    fn a_name_that_leaves_the_folder_is_not_laid_out() {
        assert!(inside("paper/main.tex") && inside("main.tex"));
        for name in [
            "",
            "/etc/passwd",
            "paper/../../x",
            "..",
            "./a",
            "a//b",
            "a/",
        ] {
            assert!(!inside(name), "{name}");
        }
    }

    /// The confinement run as the build runs it. Where the kernel has Landlock, the
    /// command reads and writes its folder and nothing else of the machine's; where it
    /// has none, nothing runs.
    #[test]
    fn a_confined_build_reads_only_its_folder_or_does_not_run() {
        let root = tempfile::tempdir().unwrap();
        let own = root.path().join("build");
        std::fs::create_dir(&own).unwrap();
        std::fs::write(root.path().join("private.txt"), "PRIVATE").unwrap();
        std::fs::write(own.join("paper.tex"), "PAPER").unwrap();
        let run = |command: &str| {
            std::process::Command::new("python3")
                .args(["-I", "-S", "-c", CONFINE])
                .arg(&own)
                .args(["--", "sh", "-c", command])
                .current_dir(&own)
                .output()
                .unwrap()
        };
        let probe = run("cat paper.tex");
        if probe.status.code() == Some(92) {
            assert!(String::from_utf8_lossy(&probe.stderr).contains("Landlock is not available"));
            assert!(probe.stdout.is_empty());
            return;
        }
        assert_eq!(probe.stdout, b"PAPER");
        let outside = run("cat ../private.txt");
        assert!(!outside.status.success() && outside.stdout.is_empty());
        let wrote = run("echo x > ../written.txt");
        assert!(!wrote.status.success());
        assert!(!root.path().join("written.txt").exists());
        assert!(run("echo x > made.txt && cat made.txt").status.success());
        assert!(!run("cat /proc/self/environ").status.success());
    }

    #[test]
    fn the_main_file_chooses_its_engine_in_its_first_lines() {
        let with = |first: &str| engine(&format!("{first}\n\\documentclass{{article}}\n"));
        assert_eq!(with("% !TEX program = xelatex"), Engine::XeLatex);
        assert_eq!(with("%!TeX program=XeLaTeX"), Engine::XeLatex);
        assert_eq!(with("  % !TEX TS-program = xelatex "), Engine::XeLatex);
        assert_eq!(with("% !TEX program = pdflatex"), Engine::PdfLatex);
        assert_eq!(with("% !TeX program = LuaLaTeX"), Engine::LuaLatex);
        assert_eq!(with("% !TEX program = latex"), Engine::PdfLatex);
        assert_eq!(with("% !TEX root = main.tex"), Engine::PdfLatex);
        assert_eq!(with("% TEX program = xelatex"), Engine::PdfLatex);
        assert_eq!(
            with("\\usepackage{fontspec} % !TEX program = xelatex"),
            Engine::PdfLatex
        );
        // Only the first five lines count.
        assert_eq!(
            engine("\n\n\n\n% !TEX program = xelatex\n"),
            Engine::XeLatex
        );
        assert_eq!(
            engine("\n\n\n\n\n% !TEX program = xelatex\n"),
            Engine::PdfLatex
        );
        assert_eq!(engine(""), Engine::PdfLatex);
    }

    #[test]
    fn a_pdf_is_named_after_its_paper() {
        assert_eq!(
            pdf_name("Decode throughput: a study"),
            "decode-throughput-a-study.pdf"
        );
        assert_eq!(pdf_name("\"; rm"), "rm.pdf");
        assert_eq!(pdf_name("…"), "paper.pdf");
    }
}
