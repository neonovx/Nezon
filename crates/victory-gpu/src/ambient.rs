//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `VICTORY_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Reflections are traced too, at half the picture's size (port of
//! VIctory-NVIDIA 2db59d4 / 9f6fb77, GPL-3.0-or-later): rays the title's
//! screen-space march resolves (`CS_ResolveScreenSpace`) take the light seen
//! on screen; the others go to the structures, find nothing, and `CS_RayMiss`
//! gives each the sky's light from the sky's cube maps.
//! `VICTORY_AMBIENT_SPECULAR` puts in, right after that program, the same
//! estimate taken along the reflected direction ([`Role::Miss`]); the
//! screen-space resolve that comes next still writes what it found over it.
//!
//! All knobs also expose `set_*_live` hooks so the F1 settings menu applies
//! changes on the very next frame without restarting.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Writes the title's glossy reflections for the last time in a frame
    /// (`CS_UpdateHistory`): without rays, indoor glossy surfaces reflect
    /// unoccluded sky glare; held to a share of the ambient light around
    /// (`VICTORY_AMBIENT_REFLECT`, after Neptune / Belobug).
    Reflect,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
    /// Gives see-through surfaces (glass, windows, eyes, glasses) the sky
    /// probe's reflection when rays find nothing
    /// (`CS_DeferredFallbacksAlpha_SkyProbe`): indoors, the bright sky in every
    /// window and pair of glasses. Held to a share of the light around as
    /// [`Role::Reflect`] is (`VICTORY_AMBIENT_REFLECT_GLASS=1`; after
    /// coastingVI's `Role::ReflectedAlpha`).
    ReflectGlass,
    /// The temporal resolve of the glass layer's reflections
    /// (`CS_TemporalResolve1_Alpha`, shader 34992f2b65a789a5; Darner's find):
    /// it writes what see-through surfaces show as their reflection, after
    /// [`Role::ReflectGlass`]'s hold has run, and builds it up from the
    /// unheld sky over seconds (the glass door's fade to white after each
    /// camera settle). Only with `VICTORY_GLASS_FIX` ([`glass_fix`]).
    GlassResolve,
}

/// `VICTORY_GLASS_FIX` (off by default; only while the title's rays find
/// nothing): what is done to [`Role::GlassResolve`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum GlassFix {
    Off,
    /// `skip`: the resolve does not run (as Darner has it with RT off); the
    /// glass keeps no reflection of its own.
    Skip,
    /// `hold[:<multiple>]`: what it wrote is held to that multiple of the
    /// ambient light around (0.5 if not given), as `hold_reflections` holds
    /// the opaque surfaces' reflections.
    Hold(f32),
}

fn parse_glass_fix(set: &str) -> GlassFix {
    let set = set.trim().to_ascii_lowercase();
    if set == "skip" {
        return GlassFix::Skip;
    }
    match set.strip_prefix("hold") {
        Some("") => GlassFix::Hold(0.5),
        Some(rest) => rest
            .strip_prefix(':')
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(GlassFix::Off, GlassFix::Hold),
        None => GlassFix::Off,
    }
}

pub(crate) fn glass_fix() -> GlassFix {
    static SET: OnceLock<GlassFix> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = parse_glass_fix(&std::env::var("VICTORY_GLASS_FIX").unwrap_or_default());
        if set != GlassFix::Off {
            tracing::info!(?set, "glass reflections' temporal resolve (VICTORY_GLASS_FIX)");
        }
        set
    })
}

/// `VICTORY_GLASS_TILES` (off by default; only while the title's rays find
/// nothing): after [`Role::GlassResolve`], a tile of the glass reflections
/// that many times darker than two or more of the tiles beside it takes
/// their colour (`1`: 3). The tiles handed to rays stay dark without them:
/// the black squares on glass table tops (results\visual-fix.md). 0: off.
pub(crate) fn glass_tiles() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = parse_glass_tiles(&std::env::var("VICTORY_GLASS_TILES").unwrap_or_default());
        if set > 0.0 {
            tracing::info!(ratio = set, "dark tiles of the glass reflections filled (VICTORY_GLASS_TILES)");
        }
        set
    })
}

fn parse_glass_tiles(set: &str) -> f32 {
    match set.trim() {
        "1" => 3.0,
        v => v.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 1.0).unwrap_or(0.0),
    }
}

/// Whether a dispatch of the program of `role` is left out
/// (`VICTORY_GLASS_FIX=skip`, while the title's rays find nothing).
pub(crate) fn skip_dispatch(role: Option<Role>) -> bool {
    role == Some(Role::GlassResolve) && glass_fix() == GlassFix::Skip && !crate::pipeline::builder_runs()
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_UpdateHistory") {
        Some(Role::Reflect)
    } else if has(b"CS_DeferredFallbacksAlpha_SkyProbe") && reflect_glass() {
        Some(Role::ReflectGlass)
    } else if has(b"CS_TemporalResolve1_Alpha") && (glass_fix() != GlassFix::Off || glass_tiles() > 0.0) {
        Some(Role::GlassResolve)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        None
    }
}

/// The program names (`CS_…`) in a container, for the diagnostics line.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn container_names(container: &[u8]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i + 3 < container.len() {
        if &container[i..i + 3] == b"CS_" {
            let end = container[i..]
                .iter()
                .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
                .map_or(container.len(), |p| i + p);
            if end - i > 5 {
                let s = String::from_utf8_lossy(&container[i..end]).into_owned();
                if !out.contains(&s) && out.len() < 6 {
                    out.push(s);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out.join(" ")
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME)
            && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit)
            && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where `CS_UpdateHistory` writes glossy reflections (R9G9B9E5 as R32_UINT).
pub(crate) const REFLECTIONS: (u8, u32) = (1, 40);
/// Where `CS_DeferredFallbacksAlpha_SkyProbe` writes see-through surfaces'
/// reflections (a float image; coastingVI's slot).
pub(crate) const REFLECTIONS_GLASS: (u8, u32) = (1, 48);

/// `VICTORY_AMBIENT_REFLECT_GLASS=1` (off by default): [`Role::ReflectGlass`].
/// Uses the cap of `VICTORY_AMBIENT_REFLECT` (0.5 when that is unset).
pub(crate) fn reflect_glass() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_REFLECT_GLASS").is_some_and(|v| v == "1"))
}
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    if set.is_empty() || set.eq_ignore_ascii_case("off") || set == "0" {
        return Set::Off;
    }
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set_cell() -> &'static Mutex<Set> {
    static SET: OnceLock<Mutex<Set>> = OnceLock::new();
    // Unset: on, at 0.8 (the launchers' value): with no rays the title's
    // diffuse light and the caps on its reflections come from the stand-in,
    // and a launch without them (play-nezon -Preset none, Neon's test 2) had
    // dark exteriors, black white paint, and mirror glasses and eyes.
    // `0` or `off`: off.
    SET.get_or_init(|| Mutex::new(parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_else(|_| "0.8".to_owned()))))
}

fn set() -> Set {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_AMBIENT_ESTIMATE") {
        return if on { Set::Estimate(1.0) } else { Set::Constant(0.8) };
    }
    *set_cell().lock().unwrap_or_else(|e| e.into_inner())
}

/// Updates `VICTORY_AMBIENT` live from the F1 menu on the next frame.
pub(crate) fn set_live(spec: &str) {
    let parsed = parse(spec);
    *set_cell().lock().unwrap_or_else(|e| e.into_inner()) = parsed;
    tracing::info!(?parsed, spec, "ambient: updated live from F1 menu");
}

/// `VICTORY_AMBIENT_SPECULAR=<share>[,<sky>[,<sky most>]]`: reflections whose
/// rays found nothing take `share` of the estimate along the reflected
/// direction instead of the sky's light; `sky` (0 to 1, 0 if not given) of
/// them stays the title's sky, made no brighter than `sky most` (1 to 16, 1 if
/// not given) times the estimate. Unset or 0: the title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
    /// The most the kept sky may be, as a multiple of the estimate (third
    /// value, 1 if not given: as before). Above 1, metal and glass outdoors
    /// keep more of the bright sky they face while rooms, whose estimate is
    /// low, stay held down.
    sky_most: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    let sky_most = parts.next().flatten().map_or(1.0, |v| v.clamp(1.0, 16.0));
    Some(Specular { share, sky, sky_most })
}

fn specular_cell() -> &'static Mutex<Option<Specular>> {
    static SET: OnceLock<Mutex<Option<Specular>>> = OnceLock::new();
    SET.get_or_init(|| {
        Mutex::new(parse_specular(&std::env::var("VICTORY_AMBIENT_SPECULAR").unwrap_or_default()))
    })
}

fn specular() -> Option<Specular> {
    *specular_cell().lock().unwrap_or_else(|e| e.into_inner())
}

/// Updates `VICTORY_AMBIENT_SPECULAR` live from the F1 menu on the next frame.
pub(crate) fn set_specular_live(spec: &str) {
    let parsed = parse_specular(spec);
    *specular_cell().lock().unwrap_or_else(|e| e.into_inner()) = parsed;
    tracing::info!(?parsed, spec, "ambient specular: updated live from F1 menu");
}

fn specular_alpha_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| {
        AtomicBool::new(std::env::var("VICTORY_AMBIENT_SPECULAR_ALPHA").is_ok_and(|v| v.trim() == "1"))
    })
}

/// Whether `Role::Miss` also runs on the alpha layer (`VICTORY_AMBIENT_SPECULAR_ALPHA=1`).
pub(crate) fn specular_alpha() -> bool {
    specular_alpha_cell().load(AtomicOrdering::Relaxed)
}

/// Updates `VICTORY_AMBIENT_SPECULAR_ALPHA` live from the F1 menu on the next frame.
pub(crate) fn set_specular_alpha_live(on: bool) {
    specular_alpha_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient specular alpha: updated live from F1 menu");
}

/// Whether a stand-in is on (for the diffuse light or for reflections):
/// set, and the title's rays find nothing.
pub(crate) fn on() -> bool {
    (set() != Set::Off || specular().is_some()) && (!crate::pipeline::builder_runs() || rt_partial())
}

/// `VICTORY_RT_PARTIAL=1` (off by default; with `VICTORY_BVH_BUILDER=1` only):
/// the title's rays are traced for reflections and shadows, and the diffuse
/// light stays the stand-in's. The screen probes' BVH tracers are left out
/// (`pipeline::make`: their 6-10 ms of the card's time is most of what the
/// diffuse light costs with rays, VIctory-NVIDIA-RT's timing light-13), the
/// diffuse stand-in keeps running while the builder does, and the
/// reflection stand-ins ([`Role::Miss`], [`Role::Reflect`]) stand aside, as
/// rays now hit. Without the builder (or with it held off) nothing changes.
pub(crate) fn rt_partial() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_RT_PARTIAL").is_some_and(|v| v == "1")
            && std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
        if on {
            tracing::info!("rays for reflections and shadows only; the diffuse light is the stand-in's (VICTORY_RT_PARTIAL)");
        }
        on
    })
}

/// `VICTORY_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
fn once_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| {
        AtomicBool::new(std::env::var_os("VICTORY_AMBIENT_ONCE").is_some_and(|v| v == "1"))
    })
}

fn once() -> bool {
    once_cell().load(AtomicOrdering::Relaxed)
}

/// Updates `VICTORY_AMBIENT_ONCE` live from the F1 menu on the next frame.
pub(crate) fn set_once_live(on: bool) {
    once_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient once: updated live from F1 menu");
}

fn parse_air(spec: &str) -> f32 {
    spec.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

fn air_cell() -> &'static Mutex<f32> {
    static SET: OnceLock<Mutex<f32>> = OnceLock::new();
    // Unset: 1.5, the launchers' value (`0`: what the title has).
    SET.get_or_init(|| Mutex::new(parse_air(&std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_else(|_| "1.5".to_owned()))))
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    *air_cell().lock().unwrap_or_else(|e| e.into_inner())
}

/// Updates `VICTORY_AMBIENT_AIR` live from the F1 menu on the next frame.
pub(crate) fn set_air_live(spec: &str) {
    let val = parse_air(spec);
    *air_cell().lock().unwrap_or_else(|e| e.into_inner()) = val;
    tracing::info!(val, spec, "ambient air: updated live from F1 menu");
}

fn parse_reflect(spec: Option<&str>) -> f32 {
    spec.and_then(|v| v.trim().parse().ok())
        .filter(|v: &f32| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0)
}

fn reflect_cell() -> &'static Mutex<f32> {
    static SET: OnceLock<Mutex<f32>> = OnceLock::new();
    SET.get_or_init(|| {
        // 0.5 whether or not VICTORY_AMBIENT_SPECULAR is set: the miss stand-in does not
        // run where CS_RayMiss is not dispatched (the cafe: 0 dispatches), and without this
        // cap CS_UpdateHistory's eyes and glasses mirror the sky again (66f9bec).
        let default = 0.5;
        let val = std::env::var("VICTORY_AMBIENT_REFLECT")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|v: &f32| v.is_finite() && *v >= 0.0)
            .unwrap_or(default);
        Mutex::new(val)
    })
}

/// The most glossy reflections may hold, as a multiple of the ambient light
/// around (`VICTORY_AMBIENT_REFLECT=<multiple>`, default `0.5`, with or
/// without `VICTORY_AMBIENT_SPECULAR`; `0` leaves
/// `CS_UpdateHistory` untouched).
fn reflect() -> f32 {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_AMBIENT_REFLECT") {
        return if on { 0.5 } else { 0.0 };
    }
    *reflect_cell().lock().unwrap_or_else(|e| e.into_inner())
}

/// Updates `VICTORY_AMBIENT_REFLECT` live from the F1 menu on the next frame.
pub(crate) fn set_reflect_live(spec: &str) {
    let val = parse_reflect(Some(spec));
    *reflect_cell().lock().unwrap_or_else(|e| e.into_inner()) = val;
    tracing::info!(val, spec, "ambient reflect cap: updated live from F1 menu");
}

/// The most of the title's own resolved light kept where the estimate is
/// lower, as a multiple of the estimate (`VICTORY_AMBIENT_MOST`, 4 unset).
/// Without rays the title resolves the sky's light outdoors and nothing
/// indoors: that sky light is the only sky visibility there is, and held to
/// 4x a screen estimate that sees only what is on screen, surfaces in shade
/// that face open sky (a truck's side, a police car) stayed about 3x darker
/// than the console's. A higher multiple keeps more of it outdoors; indoors
/// the title leaves nothing to keep, and the garbage filters still run.
fn most() -> f32 {
    static MOST: OnceLock<f32> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_AMBIENT_MOST")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(4.0)
    })
}

/// The share of the sky's light a surface takes by how much it faces up and
/// how open it is (`VICTORY_AMBIENT_SKY`, 2 unset; 0: none). The estimate sees
/// only what is on screen, and in the open the console's rays bring the sky:
/// shade that faces open sky (a truck's side) stayed about 3x darker than
/// its footage. The sky's light is the slow mean of the screen cells that
/// see no surface.
fn sky() -> f32 {
    static SKY: OnceLock<f32> = OnceLock::new();
    *SKY.get_or_init(|| {
        std::env::var("VICTORY_AMBIENT_SKY")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(2.0)
    })
}

/// How much of the title's own resolved light is kept where the screen
/// estimate is dark, as a share of the sky's slow mean
/// (`VICTORY_AMBIENT_KEEP_SKY`, 0 unset: none). The keep holds the title's
/// light to `most` times the estimate, and in a scene all in shade with no
/// sky on screen (the cafe cutscene's overcast street: the police car, the
/// building) that estimate is dark itself, so the scene read as night.
fn keep_sky() -> f32 {
    static KEEP: OnceLock<f32> = OnceLock::new();
    *KEEP.get_or_init(|| {
        std::env::var("VICTORY_AMBIENT_KEEP_SKY")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0)
    })
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=15, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float reflect_cap;
    float once; float sky; float keep_sky;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x; y: written).
#define SHARES (2 * CELLS + 1)
// After the shares: the sky's light, a slow mean of the cells that see it.
#define SKY (SHARES + 25 * CELLS)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        // NaN or infinity: every exponent bit set (no `isnan`/`isinf`, which
        // Wine's compiler lacks).
        c = any((asuint(c) & 0x7f800000u) == 0x7f800000u) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        sum += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);
    // The sky's light: the cells that see nothing (where the last place put
    // them), kept from before where none does.
    float3 sky_sum = 0; float sky_n = 0;
    for (uint j = 0; j < CELLS; j++) if (cells[CELLS + 1 + j].z >= 999.0) { sky_sum += cells[j].rgb; sky_n += 1.0; }
    // In `a`: a slow mean of the share of the picture that sees sky, by which
    // the term goes: indoors (none seen) it fades out, whatever colour stays.
    float4 sky_was = cells[SKY];
    float3 sky_rgb = sky_n >= 4.0 ? (sky_was.a > 0.0 ? lerp(sky_was.rgb, sky_sum / sky_n, follow) : sky_sum / sky_n) : sky_was.rgb;
    cells[SKY] = float4(sky_rgb, lerp(sky_was.a, sky_n / CELLS, follow));
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef SPECULAR
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level;
    found = any((asuint(found) & 0x7f800000u) == 0x7f800000u) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any((asuint(was) & 0x7f800000u) == 0x7f800000u) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    // (`reflect_cap` holds the kept sky's most here: 1 unless asked)
    was *= min(1.0, reflect_cap * dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#if defined(RAISE) || defined(REFLECT) || defined(GLASS_TILES)
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
#endif

#ifdef REFLECT
// Without traced rays, glossy reflections mirror the unoccluded sky indoors
// (white glaze on wood, counters, glass). Clamp them to a share of the local
// and room ambient light (`reflect_cap`).
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold_reflections(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 around;
    if (constant > 0.0) {
        around = float3(1.0, 0.98, 0.94) * constant;
    } else {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(width, height) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 local_l = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        around = lerp(local_l, cells[CELLS].rgb, 0.25) * level;
    }
    float3 seen_there = unpack(light[p]);
    float cap = max(dot(around, LUMA) * reflect_cap, 1e-6);
    float has = dot(seen_there, LUMA);
    if (has > cap) {
        light[p] = pack(seen_there * (cap / has));
    }
}
#endif

#ifdef GLASS_TILES
// The glass layer's resolved reflections (`Role::GlassResolve`, R9G9B9E5 as
// R32_UINT). With rays off, the tiles the title hands to rays stay dark
// (8x8 tiles of the half-size image, 16x16 here) among the sky probe's
// tiles: black squares on glass table tops. A tile darker than `air` times
// less than at least two of the four tiles beside it takes their colour,
// nearer sides counting more (`VICTORY_GLASS_TILES`). One group a tile: its
// own texels are read before any is written; a tile beside it may be being
// filled meanwhile, which can only make that side brighter.
groupshared float3 sums[5][256];
[RootSignature(RS)]
[numthreads(16, 16, 1)]
void fill_tiles(uint3 g : SV_GroupID, uint3 t : SV_GroupThreadID, uint gi : SV_GroupIndex) {
    int2 size = int2(width, height);
    int2 p = int2(g.xy) * 16 + int2(t.xy);
    bool inside = all(p < size);
    sums[0][gi] = inside ? unpack(light[p]) : 0.0;
    const int2 side[4] = { int2(-16, 0), int2(16, 0), int2(0, -16), int2(0, 16) };
    for (uint s = 0; s < 4; s++) {
        int2 q = p + side[s];
        sums[s + 1][gi] = all(q >= 0) && all(q < size) ? unpack(light[q]) : 0.0;
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint n = 128; n > 0; n >>= 1) {
        if (gi < n) {
            for (uint k = 0; k < 5; k++) sums[k][gi] += sums[k][gi + n];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (!inside) return;
    float mine = dot(sums[0][0], LUMA) / 256.0;
    float3 fill = 0;
    float weight = 0;
    uint bright = 0;
    for (uint s2 = 0; s2 < 4; s2++) {
        float3 c = sums[s2 + 1][0] / 256.0;
        if (dot(c, LUMA) > max(mine * air, 1e-4)) {
            float d = s2 == 0 ? float(t.x) : s2 == 1 ? 15.0 - float(t.x) : s2 == 2 ? float(t.y) : 15.0 - float(t.y);
            float w = 1.0 / (d + 1.0);
            fill += w * c;
            weight += w;
            bright++;
        }
    }
    if (bright >= 2) light[p] = pack(fill / weight);
}
#endif

#ifdef REFLECT_GLASS
// See-through surfaces' sky-probe reflections (`Role::ReflectGlass`), a float
// image: held to a share of the local and room ambient light, as
// `hold_reflections` holds the opaque ones.
RWTexture2D<float3> glass : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold_glass(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 around;
    if (constant > 0.0) {
        around = float3(1.0, 0.98, 0.94) * constant;
    } else {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(width, height) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 local_l = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        around = lerp(local_l, cells[CELLS].rgb, 0.25) * level;
    }
    float3 seen_there = glass[p];
    seen_there = any((asuint(seen_there) & 0x7f800000u) == 0x7f800000u) ? 0.0 : max(seen_there, 0.0);
    float cap = max(dot(around, LUMA) * reflect_cap, 1e-6);
    float has = dot(seen_there, LUMA);
    glass[p] = has > cap ? seen_there * (cap / has) : seen_there;
}
#endif

#ifdef RAISE
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    // The sky seen from here (`VICTORY_AMBIENT_SKY`): its light, by how much
    // the surface faces up (the camera is taken as level) and how open it is.
    if (sky > 0.0) found += cells[SKY].rgb * sky * saturate(0.5 + 0.5 * n.y) * open * saturate(cells[SKY].a * 4.0);
    float3 was = unpack(light[p]);
    // Magenta/violet garbage the probes' memory held (green far under red and
    // blue): dropped, as VIctory-Belobug-AMD does.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    // And the bluer kind of it (blue over 2.5x green and over red): left as
    // a faint violet by the line above. The sky's light keeps green above
    // 0.4x blue, sunsets keep blue low, so neither is touched.
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    // (`VICTORY_AMBIENT_KEEP_SKY`) Where the estimate is dark because the
    // whole picture is in shade (a street under an overcast sky, no sky on
    // screen), the title's own sky light is kept up to that share of the
    // sky's slow mean, by how open the surface is and how much it faces up.
    if (keep_sky > 0.0) top = max(top, dot(cells[SKY].rgb, LUMA) * keep_sky * open * saturate(0.5 + 0.5 * n.y));
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    float3 now = max(was, found);
    light[p] = pack(now);
    if (once > 0.0) {
        // At the places the next keep reads, the share of the light that is
        // the title's own.
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, 1.0, 0.0, 0.0);
        }
    }
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS + 1) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// Only with `VICTORY_AMBIENT_REFLECT_GLASS=1`; one that does not build leaves the rest.
    reflect_glass: Option<ID3D12PipelineState>,
    /// Only with `VICTORY_GLASS_TILES`; as above.
    glass_tiles: Option<ID3D12PipelineState>,
    specular: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is built here; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("hold_reflections"))?;
    let reflect_glass = if reflect_glass() {
        pipeline("REFLECT_GLASS", s!("hold_glass"))
            .inspect_err(|e| tracing::warn!(%e, "the glass reflections' hold did not build (VICTORY_AMBIENT_REFLECT_GLASS)"))
            .ok()
    } else {
        None
    };
    let glass_tiles = if glass_tiles() > 0.0 {
        pipeline("GLASS_TILES", s!("fill_tiles"))
            .inspect_err(|e| tracing::warn!(%e, "the glass reflections' tile fill did not build (VICTORY_GLASS_TILES)"))
            .ok()
    } else {
        None
    };
    let specular = pipeline("SPECULAR", s!("reflect_light"))?;
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        reflect_glass,
        glass_tiles,
        specular,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: AtomicBool = AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`] and [`Role::Miss`].
    pub(crate) depth: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's except for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky, .. } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0, sky_most: 1.0 });
    tracing::info!(
        "a stand-in for reflections (VICTORY_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {} of water or the alpha layer \
         and {} before a frame's light was kept left as the title had them",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
    );
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use AtomicOrdering::Relaxed;
    let Some(pass) = pass() else {
        return false;
    };
    if role == Role::ReflectGlass && pass.reflect_glass.is_none() {
        return false;
    }
    // With rays for reflections (`VICTORY_RT_PARTIAL`), what they found stays.
    if matches!(role, Role::Miss | Role::Reflect | Role::ReflectGlass | Role::GlassResolve) && crate::pipeline::builder_runs() {
        return false;
    }
    let glass_cap = match glass_fix() {
        GlassFix::Hold(cap) => cap,
        _ => 0.0,
    };
    let tiles = if role == Role::GlassResolve { pass.glass_tiles.as_ref() } else { None };
    if role == Role::GlassResolve && glass_cap == 0.0 && tiles.is_none() {
        return false;
    }
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => (s.share, s.sky),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    let air_cap = air();
    if role == Role::Air && (constant > 0.0 || air_cap == 0.0) {
        return false;
    }
    let reflect_cap = reflect();
    if role == Role::Reflect && reflect_cap == 0.0 {
        return false;
    }
    // (glass: the same cap, 0.5 when `VICTORY_AMBIENT_REFLECT` leaves it at 0)
    let reflect_cap = if role == Role::ReflectGlass && reflect_cap == 0.0 { 0.5 } else { reflect_cap };
    // (the glass layer's resolve: its own cap)
    let reflect_cap = if role == Role::GlassResolve { glass_cap } else { reflect_cap };
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; 15];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = 0.04f32.to_bits();
    words[9] = most().to_bits();
    // (the glass tiles' fill takes its ratio there)
    words[10] = if role == Role::GlassResolve { glass_tiles() } else { air_cap }.to_bits();
    // (the miss program's pass takes the kept sky's most there)
    let sky_most = specular().map_or(1.0, |s| s.sky_most);
    words[11] = if role == Role::Miss { sky_most } else { reflect_cap }.to_bits();
    words[12] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    words[13] = sky().to_bits();
    words[14] = keep_sky().to_bits();
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 15, words.as_ptr().cast(), 0);
        if let Some(depth) = views.depth {
            l.SetComputeRootDescriptorTable(1, depth);
        }
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Relaxed);
            }
            Role::Air => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            Role::Reflect => run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1),
            Role::GlassResolve => {
                if glass_cap > 0.0 {
                    run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
                // Twice: a dark tile among other dark ones has two bright
                // sides only once those are filled (Neon's 2378 capture:
                // 2,153 tiles the first time, 1,135 more the second).
                if let Some(pso) = tiles {
                    run(pso, views.size[0].div_ceil(16), views.size[1].div_ceil(16), 1);
                    run(pso, views.size[0].div_ceil(16), views.size[1].div_ceil(16), 1);
                }
            }
            Role::ReflectGlass => match &pass.reflect_glass {
                Some(pso) => run(pso, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1),
                None => {}
            },
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                run(&pass.place, 8, 9, 1);
                run(&pass.gather, 20, 45, 1);
                run(&pass.specular, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn glass_tiles_settings() {
        assert_eq!(parse_glass_tiles(""), 0.0);
        assert_eq!(parse_glass_tiles("0"), 0.0);
        assert_eq!(parse_glass_tiles("1"), 3.0);
        assert_eq!(parse_glass_tiles(" 5 "), 5.0);
        assert_eq!(parse_glass_tiles("x"), 0.0);
    }

    #[test]
    fn glass_fix_settings() {
        assert_eq!(parse_glass_fix(""), GlassFix::Off);
        assert_eq!(parse_glass_fix("0"), GlassFix::Off);
        assert_eq!(parse_glass_fix("skip"), GlassFix::Skip);
        assert_eq!(parse_glass_fix(" Skip "), GlassFix::Skip);
        assert_eq!(parse_glass_fix("hold"), GlassFix::Hold(0.5));
        assert_eq!(parse_glass_fix("hold:0.2"), GlassFix::Hold(0.2));
        assert_eq!(parse_glass_fix("hold:x"), GlassFix::Off);
        assert_eq!(parse_glass_fix("holder"), GlassFix::Off);
        assert_eq!(role(b"..CS_TemporalResolve1_Alpha_68979fba_Wrapped.."), None);
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0, sky_most: 1.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25, sky_most: 1.0 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0, sky_most: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0, sky_most: 1.0 }));
        assert_eq!(parse_specular("0.6,0.5,3"), Some(Specular { share: 0.6, sky: 0.5, sky_most: 3.0 }));
        assert_eq!(parse_specular("0.6,0.5,0.2"), Some(Specular { share: 0.6, sky: 0.5, sky_most: 1.0 }));
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"CS_UpdateHistory_1234abcd"), Some(Role::Reflect));
        assert_eq!(role(b"CS_TemporalResolve"), None);
        assert_eq!(role(b"..CS_RayMiss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role(b"..CS_RayMiss_Volumetrics_3c5d8c00_Wrapped.."), None);
        assert_eq!(role(b"..CS_ScreenProbe_RayMiss_80a88544_Wrapped.."), None);
    }

    fn settle(level: f32, a: f32, title: &[f32], once: bool) -> Vec<f32> {
        let mut light = title.to_vec();
        let mut share = vec![1.0f32; title.len()];
        for _ in 0..500 {
            let sent: f32 = light
                .iter()
                .zip(&share)
                .map(|(l, s)| a * l * if once { *s } else { 1.0 })
                .sum::<f32>()
                / title.len() as f32;
            for (i, t) in title.iter().enumerate() {
                light[i] = t.max(level * sent);
                share[i] = t / light[i].max(1e-6);
            }
        }
        light
    }

    #[test]
    fn once_is_one_bounce_of_the_titles_light() {
        for a in [0.6f32, 0.9] {
            let one_bounce = 0.8 * a * 1.0 / 2.0;
            let fed = settle(0.8, a, &[1.0, 0.0], false)[1];
            let once = settle(0.8, a, &[1.0, 0.0], true)[1];
            assert!(
                (fed - one_bounce / (1.0 - 0.8 * a / 2.0)).abs() < 1e-4,
                "a={a}: fed back {fed}"
            );
            assert!((once - one_bounce).abs() < 1e-4, "a={a}: once {once}");
            assert!(fed > 1.3 * once);
        }
        assert_eq!(settle(0.8, 0.6, &[1.0, 1.0], true), vec![1.0, 1.0]);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }
}
