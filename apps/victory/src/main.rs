//! `victory`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

mod census;
mod inspect;
#[cfg(windows)]
mod loading;
mod progress;
#[cfg(all(windows, feature = "diagnostics"))]
mod replay;
mod run;
mod shader;
mod translate;
#[cfg(windows)]
mod warm;

// `--features mimalloc`: mimalloc in place of the system heap. (Diagnostics
// builds count blocks with their own allocator, `victory_gpu::copystat`.)
#[cfg(all(feature = "mimalloc", not(feature = "diagnostics")))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "victory",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the configured
    /// game and test-title directories.
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`VICTORY_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
        /// Warm the run's shader cache: a file of shader hashes (the 16
        /// hex digits a run's log names a shader by, anywhere in a line);
        /// the containers with those hashes are translated into the
        /// cache and nothing else is done. Set `VICTORY_HOST_WAVE` and
        /// `VICTORY_VIEW_LIMIT` to what the run's log says of the host.
        #[arg(long)]
        warm: Option<PathBuf>,
    },
    /// Translate every shader found (as `translate` finds them) into the
    /// shader cache, so that no run has to: a few minutes, once per change
    /// of the translator.
    Shaders {
        paths: Vec<PathBuf>,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// Make the host pipelines of every pipeline the title ever created
    /// (runs with `VICTORY_PIPELINE_BOOK=1` write them down), so that the
    /// driver's cache on disk has them before a run needs one: once per change
    /// of the translator or the driver. Goes on where it was stopped.
    #[cfg(windows)]
    Warm {
        /// Processes at once (default: two thirds of the logical cores).
        #[arg(long)]
        jobs: Option<usize>,
        /// At most this many pipelines.
        #[arg(long)]
        limit: Option<usize>,
        /// Those made before too.
        #[arg(long)]
        again: bool,
        /// Only the pipelines earlier runs drew with.
        #[arg(long)]
        used: bool,
        /// (What the processes it starts are given.)
        #[arg(long, hide = true)]
        these: Option<String>,
    },
    /// Preload (after Whiplash NVIDIA's): `shaders` over the title's folder,
    /// then `warm` of the pipelines earlier runs drew with, each said as it
    /// goes, so that a run does not stop to translate shaders or make
    /// pipelines while it plays. Run it with the run's own switches (the
    /// translations depend on them); what is done is kept, so it is quick
    /// when nothing changed, and goes on where it was when stopped. A change
    /// of the translator or the driver needs it again.
    #[cfg(windows)]
    Preload {
        /// The title's folder (default: the configured game folder).
        paths: Vec<PathBuf>,
        /// Threads to translate with, processes to make pipelines in
        /// (default: every logical core, then two thirds of them).
        #[arg(long)]
        jobs: Option<usize>,
        /// Every pipeline earlier runs created, not only those they drew with
        /// (a long while: tens of thousands).
        #[arg(long)]
        all: bool,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Run a captured frame's GPU work again (diagnostics builds; see
    /// docs/replay.md).
    #[cfg(all(windows, feature = "diagnostics"))]
    Replay(replay::Replay),
    /// Show the resolved configuration and check it.
    Config,
    /// Check NVIDIA Streamline, DLSS and DLSS Frame Generation on this PC
    /// without the title (`VICTORY_STREAMLINE_DIR`, `VICTORY_DLSS_MODE`,
    /// `VICTORY_DLSS_PRESET`): what loads and what this GPU supports; with
    /// --device, the host device handed over and DLSS run three times on
    /// stand-in textures; with --present too, three seconds of presents with
    /// frame generation in a window of ours.
    #[cfg(windows)]
    UpscalerCheck {
        /// The output size, `<width>x<height>`.
        #[arg(long, default_value = "2560x1440")]
        output: String,
        /// Make the host device and run DLSS on it.
        #[arg(long)]
        device: bool,
        /// Present for three seconds with frame generation (with --device).
        #[arg(long)]
        present: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

fn main() -> Result<()> {
    victory_core::logging::init("info");
    // The audio recorder `run` starts for `VICTORY_AUDIO_CAPTURE`.
    #[cfg(all(windows, feature = "diagnostics"))]
    if victory_hle::modules::audio::capture::child() {
        return Ok(());
    }
    let cli = Cli::parse();
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
            warm,
        } => {
            // `VICTORY_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            if let Some(n) = std::env::var("VICTORY_VIEW_LIMIT").ok().and_then(|v| v.parse().ok()) {
                victory_shader::emit::set_view_heap_limit(n);
            }
            // `VICTORY_HOST_WAVE=32`: translate as for a GPU whose waves are at most 32 lanes
            if let Some(n) = std::env::var("VICTORY_HOST_WAVE").ok().and_then(|v| v.parse().ok()) {
                victory_shader::emit::set_host_max_wave(n);
            }
            // `VICTORY_VIEW_REBASE=1`: as a run with rebased buffer views translates.
            if std::env::var_os("VICTORY_VIEW_REBASE").is_some_and(|v| v == "1") {
                victory_shader::emit::set_view_rebase(true);
            }
            // `VICTORY_WRITE_MARKS=1`: with the written pieces marked.
            if std::env::var_os("VICTORY_WRITE_MARKS").is_some_and(|v| v == "1") {
                victory_shader::emit::set_write_marks(true);
                if std::env::var_os("VICTORY_WRITE_MARKS_WAVE").is_some_and(|v| v == "1") {
                    victory_shader::emit::set_write_marks_wave(true);
                }
            }
            if let Some(file) = warm {
                return translate::warm(paths, &file, jobs);
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::Shaders { paths, jobs } => translate::precompile(paths, jobs),
        #[cfg(windows)]
        Command::Warm { jobs, limit, again, used, these } => warm::run(jobs, limit, again, used, these),
        #[cfg(windows)]
        Command::Preload { paths, jobs, all } => {
            if std::env::var_os("VICTORY_PRELOAD_WINDOW").is_some() {
                write_to_own_console();
            }
            let began = std::time::Instant::now();
            println!();
            println!("Preloading shaders: every shader of the title is translated into the cache, then the");
            println!("pipelines earlier runs {} are made, so that the game does not stop", if all { "created" } else { "drew with" });
            println!("to make them while you play. What is done is kept: closed now, the next preload goes on");
            println!("from there. The first time takes a minute or two; with nothing new, about half a minute.");
            println!();
            println!("Step 1 of 2: translating shaders");
            progress::step(1, 2, "Translating shaders");
            translate::precompile(paths, jobs)?;
            println!();
            println!("Step 2 of 2: making pipelines");
            progress::step(2, 2, "Building pipelines");
            warm::run(jobs, None, false, !all, None)?;
            println!();
            println!("Shaders preloaded in {:.1} min.", began.elapsed().as_secs_f64() / 60.0);
            Ok(())
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            title_args,
        } => {
            #[cfg(windows)]
            if execute && std::env::var_os("VICTORY_PRELOAD").is_some_and(|v| v == "1") {
                preload_first(&exe);
            }
            victory_hle::runtime::set_title_args(title_args);
            run::run(&exe, unimplemented, strict, execute, console)
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        Command::Replay(options) => replay::run(options),
        Command::Config => show_config(),
        #[cfg(windows)]
        Command::UpscalerCheck { output, device, present } => {
            let size = output
                .split_once(['x', 'X'])
                .and_then(|(w, h)| Some([w.trim().parse().ok()?, h.trim().parse().ok()?]))
                .ok_or_else(|| anyhow::anyhow!("--output {output}: not <width>x<height>"))?;
            for line in victory_hle::streamline::check(size, device || present, present) {
                println!("{line}");
            }
            Ok(())
        }
    }
}

/// `VICTORY_PRELOAD=1` with `run --execute`: `victory preload` over the
/// title's folder first, in a process of its own with this run's switches
/// (the translations depend on them), then the run goes on whatever came of
/// it (after Whiplash NVIDIA's `play --preload`). Its lines go to the
/// console window even when this run's output goes to a log (the launcher's
/// runs pipe it to one), so the player sees it work before the game starts.
#[cfg(windows)]
fn preload_first(exe: &std::path::Path) {
    let folder = std::fs::canonicalize(exe)
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| exe.parent().map(std::path::Path::to_path_buf).unwrap_or_default());
    // The console window this run has, if one shows: started without a window
    // (CREATE_NO_WINDOW, as the launcher starts its runs) a process still has a
    // console, but nobody sees it.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleWindow() -> *mut std::ffi::c_void;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindowVisible(window: *mut std::ffi::c_void) -> i32;
    }
    // SAFETY: plain queries.
    let shown = unsafe {
        let window = GetConsoleWindow();
        !window.is_null() && IsWindowVisible(window) != 0
    };
    let console = shown.then(|| std::fs::OpenOptions::new().write(true).open("CONOUT$").ok()).flatten();
    let say = |line: &str| {
        println!("{line}");
        if let Some(mut c) = console.as_ref().and_then(|c| c.try_clone().ok()) {
            use std::io::Write;
            let _ = writeln!(c, "{line}");
        }
    };
    say("VICTORY_PRELOAD=1: preloading shaders before the game starts (victory preload)...");
    let began = std::time::Instant::now();
    let mut command = match std::env::current_exe() {
        Ok(program) => std::process::Command::new(program),
        Err(e) => {
            say(&format!("The preload did not start ({e}). Starting the game."));
            return;
        }
    };
    command.arg("preload").arg(&folder).env_remove("VICTORY_PRELOAD").stdin(std::process::Stdio::null());
    // `VICTORY_LOADING_WINDOW=1`: a window with a bar, the count, the time left, Quit and Play now
    // (loading.rs), in place of the console lines.
    if std::env::var_os("VICTORY_LOADING_WINDOW").is_some_and(|v| v == "1") {
        let done = loading::run(command, &say);
        let minutes = began.elapsed().as_secs_f64() / 60.0;
        match done {
            loading::Outcome::Finished(Ok(s)) if s.success() => {
                say(&format!("Shaders preloaded in {minutes:.1} min. Starting the game."));
            }
            loading::Outcome::Finished(Ok(s)) => {
                say(&format!("The preload stopped ({s}) after {minutes:.1} min; what it did is kept. Starting the game."));
            }
            loading::Outcome::Finished(Err(e)) => say(&format!("The preload did not start ({e}). Starting the game.")),
            loading::Outcome::PlayNow => say(&format!(
                "Play now: the preload was stopped after {minutes:.1} min; what it did is kept. Starting the game."
            )),
            loading::Outcome::Quit => {
                say(&format!("Quit: the preload was stopped after {minutes:.1} min; what it did is kept. No game."));
                std::process::exit(0);
            }
        }
        return;
    }
    match console.as_ref() {
        Some(c) => {
            if let (Ok(out), Ok(err)) = (c.try_clone(), c.try_clone()) {
                command.stdout(out).stderr(err);
            }
        }
        // No console at all (the launcher starts its runs without a window):
        // the preload gets a window of its own, which it writes to.
        None => {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x10;
            command.creation_flags(CREATE_NEW_CONSOLE).env("VICTORY_PRELOAD_WINDOW", "1");
        }
    }
    let done = command.status();
    let minutes = began.elapsed().as_secs_f64() / 60.0;
    match done {
        Ok(s) if s.success() => say(&format!("Shaders preloaded in {minutes:.1} min. Starting the game.")),
        Ok(s) => say(&format!("The preload stopped ({s}) after {minutes:.1} min; what it did is kept. Starting the game.")),
        Err(e) => say(&format!("The preload did not start ({e}). Starting the game.")),
    }
}

/// The preload [`preload_first`] started in a window of its own: its output
/// and error output go to that window (a child is handed its parent's
/// handles, here the run's log), and the window says what it is.
#[cfg(windows)]
fn write_to_own_console() {
    use std::os::windows::io::IntoRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetStdHandle(which: u32, handle: *mut std::ffi::c_void) -> i32;
        fn SetConsoleTitleW(title: *const u16) -> i32;
    }
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    if let Ok(out) = std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$") {
        let handle = out.into_raw_handle();
        // SAFETY: a console handle of ours, kept open for the process's life.
        unsafe {
            SetStdHandle(STD_OUTPUT_HANDLE, handle);
            SetStdHandle(STD_ERROR_HANDLE, handle);
        }
    }
    let title: Vec<u16> = "Nezon: preloading shaders before the game starts".encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated title.
    unsafe { SetConsoleTitleW(title.as_ptr()) };
}

fn show_config() -> Result<()> {
    let cfg = victory_core::Config::load()?;
    let status = |p: &Option<PathBuf>| match p {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!(
        "config file : {}",
        cfg.source
            .as_ref()
            .map_or("(none)".into(), |p| p.display().to_string())
    );
    println!("game_dir    : {}", status(&cfg.game_dir));
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for t in &cfg.test_titles {
        println!("test_title  : {}", status(&Some(t.clone())));
    }
    for p in cfg
        .game_dir
        .iter()
        .chain(&cfg.test_titles)
        .chain([&cfg.cache_dir, &cfg.data_dir])
    {
        if let Err(e) = victory_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// Paths given on the command line, or the configured game + test titles.
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let cfg = victory_core::Config::load()?;
    let all: Vec<PathBuf> = cfg.game_dir.into_iter().chain(cfg.test_titles).collect();
    anyhow::ensure!(
        !all.is_empty(),
        "no paths given and none configured (see victory.example.toml)"
    );
    Ok(all)
}
