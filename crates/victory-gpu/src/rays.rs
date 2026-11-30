//! The host's own ray-tracing structures, which the host's hardware walks
//! for the title's loop (`VICTORY_HW_RT=1`; off unless set).
//!
//! The title walks structures of its own in title memory with programs of
//! its own; only the test of one node is an instruction, which the
//! translation emulates. Translated with `VICTORY_HW_RT`, the node test of a
//! walking program answers the box tests of a top level from a ray query of
//! the host's, and the title's loop tests only the triangles the query found
//! (`victory_shader::emit`, `walk.rs`, which says how). This module keeps
//! the host's side of that:
//!
//! - which top-level structures a dispatch may walk: the views whose
//!   addresses the program takes (at most [`RAY_ROOTS`]; with more the
//!   dispatch asks nothing, and its walks are the title's as they stand);
//! - a **mirror** of each, made again in every list ahead of the first
//!   dispatch that walks it, and again after a dispatch of the structure
//!   builder in that list: a pass of ours reads the title's instances on the
//!   card (the structures are whole only there, [`crate::memory`]), writes an
//!   instance of the host's for each, and the host builds a top-level
//!   structure of them. The pass also writes what a walk needs of the
//!   title's structure (`SLOT_RAY_ROOTS`: where the root is, its pointer,
//!   where the instances begin): the title builds its top levels every
//!   frame, and only the card knows where the root came to lie. While the
//!   host's structure has no room for every instance, none of that is
//!   written and the walks are the title's;
//! - structures of the host's with the **triangles** of bottom levels, each
//!   built from the title's triangle nodes (two triangles to a node, the
//!   second where the node is marked as two) once the structure builder has
//!   left the bottom level alone for [`QUIET`] frames, and used while the
//!   bottom level's header is the one it was made from. The host's instance
//!   carries where the triangle nodes begin, so a candidate's number is a
//!   node pointer of the title's.
//!
//! What an instance of the title's becomes, in this order:
//!
//! - nothing, where its walk finds nothing whatever the ray: no node to
//!   begin at, a box node there without a child a walk goes to, a node
//!   there that the card has no copy of (a walk reads zeros; the host is
//!   asked for the page), or a triangle node with fewer than three vertices
//!   free of NaN (and, with `VICTORY_RAY_FLAT=drop`, a record that is not
//!   sound: a matrix into the bottom level that flattens every ray, is not
//!   numbers or does not turn back, a walk that begins at no box or
//!   triangle node);
//! - nothing, where its box in the tree is switched off (a NaN);
//! - the triangles of its bottom level, where the host has them and the
//!   walk begins at a box node (the walk of the host's answers the test of
//!   that node), under the inverse of the matrix the title's loop enters the
//!   bottom level by. The title's builder opens big bottom levels up into
//!   several instances of their parts; one of them stands for all (they have
//!   the same matrix), the others are left out;
//! - the box the title's own structure has for it (the child of its parent
//!   node that names it), a little wider, as a unit cube under a matrix: the
//!   title's loop then walks the bottom level itself, as it stands;
//! - where that box says nothing (it is not finite; its minimum lies above
//!   its maximum, which this layer's node test enters with every ray,
//!   `victory_shader::bvh::upside_down_misses`; or the parent the instance
//!   gives does not name it): the box around the boxes of the node its walk
//!   begins at, out of the bottom level's space, and failing that a box
//!   around everything. `VICTORY_RAY_UNBOUNDED=off` switches an instance
//!   whose box is not finite off in the title's own structure instead.
//!
//! The passes read title memory as the card has it. What no program came
//! to of late has no copy there and reads as zeros: a bottom level's memory
//! is asked for a frame before its triangles are taken
//! ([`crate::memory::want`]), the pass says when a node had no copy all the
//! same, and the triangles are taken again.
//!
//! Lists are recorded on many threads and run in the order they are
//! submitted. Each list makes the mirrors it uses itself, so one buffer per
//! structure serves all of them; what must be there before any list runs
//! (the cube) is built at once on the queue; a bottom level's structure is
//! entered into the table the mirrors read by the list that builds it, on
//! the card, so no list that runs earlier finds it.
//!
//! A bottom level no mirror has found for [`UNWALKED`] frames (streamed out,
//! or under another header now) is forgotten: its place in the table and its
//! structure's memory are given to others. One whose header changes keeps
//! its entry (what moves every frame would fill the table otherwise).
//!
//! | variable | does |
//! |---|---|
//! | `VICTORY_HW_RT=1` | the host's hardware walks for the title's loop |
//! | `VICTORY_HW_RT_COUNT=1` | with it: what the walks do is counted (a line every ten seconds; slower) |
//! | `VICTORY_HW_RT_VERIFY=1` | instead: the walks stay, and every triangle they hit is looked for in the host's structures |
//! | `VICTORY_RAY_UNBOUNDED=off` | an instance without a finite box is switched off in the title's structure (with or without the above) |
//! | `VICTORY_RAY_UNBOUNDED=skip` | it is left out of the mirror only (not sound where such an instance holds anything) |
//! | `VICTORY_RAY_TRIANGLES=0` | no structures of bottom levels: every instance a box |
//! | `VICTORY_RAY_FLAT=drop` | an instance whose record is not sound is left out: a matrix that flattens every ray or does not turn back, a walk that begins at no box or triangle node (faster; what walks of the title's find in them is not found then) |
//! | `VICTORY_RAY_MB` | the most card memory for the bottom levels' structures (unset: 768, and up to 1,536 while the card has 2 GB of its budget to spare) |
//! | `VICTORY_RAY_TOP=fast` | the host's top levels are built the fast way, not the one that traces fastest |
//! | `VICTORY_RAY_MIRRORS=held` | the mirrors ahead of a list's walks are left to its submission, and not made where the one before still holds ([`AtSubmission`]; off: the check does not yet say it is sound) |

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use victory_shader::emit::{RAY_COUNTS, RAY_RECORD_DWORDS, RAY_RECORDS, RAY_ROOTS};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::{Interface, s};

use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};

const ROOTS: usize = RAY_ROOTS as usize;
/// Dwords of the notes each structure's pass keeps.
const NOTE: usize = 16;
/// Instances a mirror begins with room for.
const FIRST: u32 = 64;
/// The most a mirror has room for.
const MOST: u32 = 1 << 17;
/// A structure no dispatch named for so many frames gives its place up.
const IDLE: u64 = 120;
/// Entries of the table of bottom levels, and the dwords of one (the
/// pass's `TABLE`). A power of two, and four times what it was: with 8,192
/// entries and eight places each, a drive through the city (3,000 to 3,800
/// bottom levels known at a time) left a handful without a place for good,
/// each of them a box whose bottom level every ray through it walked by
/// the node test (docs/hw-rt-city.md).
const TABLE: usize = 32768;
const ENTRY: usize = 32;
/// Places a bottom level may have in the table (the pass looks at as many:
/// its `PROBES`).
const PROBES: usize = 16;
/// The entry's dword that says why a bottom level has no structure of the
/// host's ([`WHY_YOUNG`] and the others), for what the walks count.
const WHY: usize = 22;
/// Not yet: told of lately, the builder still at it, or its triangles being
/// taken.
const WHY_YOUNG: u32 = 0;
/// Its header is none the host makes a structure of.
const WHY_HEADER: u32 = 1;
/// No memory for its structure.
const WHY_MEMORY: u32 = 2;
/// Dwords of the buffer of claims (the pass's `CLAIMS`).
const CLAIMS: u64 = 16384;
/// Where in the notes each structure's counts of why an instance is a box
/// around everything begin (the pass's `count_why`), and the dwords of one
/// structure's.
const WHYS_AT: usize = 96;
const WHYS: usize = 8;
/// Bottom levels a mirror tells of at most (the pass's `WANTED`), and where
/// in the notes: the count's dword, the first record's, a record's dwords.
const WANTED: usize = 256;
const WANTED_COUNT: usize = 128;
const WANTED_AT: usize = 256;
const WANTED_DWORDS: usize = 20;
/// Where in the notes the records of what a check did not find are (the
/// pass's `RECORDS_AT`, in bytes), and the bytes of the notes.
const RECORDS_AT: usize = WANTED_AT + WANTED * WANTED_DWORDS;
/// Where in the notes sixteen of the instances that are a box around
/// everything are noted, four dwords each (the pass's `SOME_AT`, in bytes).
const SOME_AT: usize = RECORDS_AT + (RAY_RECORDS * RAY_RECORD_DWORDS) as usize;
/// Where in the notes the mirrors ask for pages of title memory that have no
/// copy on the card (the pass's `LACK_AT`, in bytes), and how many places.
const LACK_AT: usize = SOME_AT + 64;
const LACKS: usize = 64;
/// Where in the notes the mirror dumps what the first lacking records name
/// (the pass's `DUMP_AT`, in bytes), how many, and the dwords of one: the
/// record's first three dwords and a spare, the instance node (32), the
/// triangle node (16), the bottom level's header (16), then the directory's
/// entries of the three and the bottom level's key.
const DUMP_AT: usize = LACK_AT + LACKS;
const DUMPS: usize = 4;
const DUMP_DWORDS: usize = 72;
/// Where the mirror notes an instance whose walk begins at triangle 2 or 3
/// of a node (the pass's `LEAF_AT`, in bytes): the bottom level's key, the
/// pointer, the instance and how many of the four vertices are numbers, the
/// node's 16 dwords, then how many such instances the mirrors came to.
const LEAF_AT: usize = DUMP_AT + DUMPS * DUMP_DWORDS;
const LEAF_DWORDS: usize = 21;
const NOTES: usize = 4 * (LEAF_AT + LEAF_DWORDS + 3);
/// Triangle nodes whose triangles are taken in one frame, and of one
/// bottom level, at most.
const NODES_A_FRAME: u32 = 200_000;
const NODES_MOST: u32 = 600_000;
/// For so many frames the structure builder has not come to a bottom level
/// before the host takes its triangles (it unpacks a shipped one in stages).
const QUIET: u64 = 30;
/// The memory the bottom levels' structures are placed in, a piece.
const ARENA: u64 = 64 << 20;
/// A bottom level no mirror found for so many frames that had walks is forgotten: its
/// entry in the table and the host's structure of it give their places up.
const UNWALKED: u64 = 900;
/// In place of the key of an entry given up (0 ends a look in the table).
const GONE: u32 = u32::MAX;
/// Under want of memory a bottom level's structure is given up once no
/// mirror has found it for so many frames that had walks ([`UNWALKED`]
/// otherwise): what the drive has left behind makes room for what it comes
/// to.
const PRESSED: u64 = 64;
/// The card memory the bottom levels' structures may take without asking
/// (`VICTORY_RAY_MB` sets it, and is then all they take), the most they take
/// while the card has [`SPARE`] bytes of its budget left over, in bytes.
const FLOOR_MB: u64 = 768;
const CEILING_MB: u64 = 1536;
const SPARE: u64 = 2048 << 20;
/// The entry's dword a mirror writes the frame to.
const STAMP: usize = 20;

/// How the translation has the host's hardware walk (`VICTORY_HW_RT`,
/// `VICTORY_HW_RT_VERIFY`; `victory_shader::emit`, `walk.rs`): 0 not at all.
pub(crate) fn mode() -> u32 {
    victory_shader::emit::ray_settings()
}

/// `VICTORY_RAY_UNBOUNDED`: what becomes of an instance without a finite
/// box, as the pass's flags: 0 a box around everything, 1 (`skip`) left out
/// of the mirror, 2 (`off`) switched off in the title's own structure.
fn unbounded() -> u32 {
    static SET: OnceLock<u32> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("VICTORY_RAY_UNBOUNDED").as_deref() {
        Ok("skip") => 1,
        Ok("off") => 2,
        _ => 0,
    })
}

/// Whether instances without a finite box are switched off in the title's
/// structures (`VICTORY_RAY_UNBOUNDED=off`): then the pass runs ahead of
/// every program that walks, whether it asks the host's structures or not.
pub(crate) fn culls() -> bool {
    unbounded() == 2
}

/// Whether anything here is on.
pub(crate) fn on() -> bool {
    mode() != 0 || culls()
}

/// `VICTORY_RAY_TRIANGLES=0`: no structures of bottom levels.
fn takes_triangles() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| mode() != 0 && std::env::var_os("VICTORY_RAY_TRIANGLES").is_none_or(|v| v != "0"))
}

/// `VICTORY_RAY_FLAT=drop`: an instance whose matrix flattens every ray is
/// left out of the mirrors (faster, and another picture: the pass's bit 5).
fn drops_flat() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAY_FLAT").is_some_and(|v| v == "drop"))
}

/// `VICTORY_RAY_MB`: the most card memory for the bottom levels' structures,
/// if it is set.
fn budget_set() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| std::env::var("VICTORY_RAY_MB").ok().and_then(|v| v.parse::<u64>().ok()).map(|mb| mb << 20))
}

/// The most card memory for the bottom levels' structures: what
/// `VICTORY_RAY_MB` says, else [`FLOOR_MB`], and up to [`CEILING_MB`] while
/// the card has room to spare (`spare`: what is left of the card's budget
/// for this process, as the system counts it; none where it does not say).
///
/// In the city the structures of what is in sight ask for more than 768 MB
/// (a live drive turned 756 bottom levels down at that), and the card then
/// had 2.5 of its 15.6 GB left: the first half of that goes to them, and no
/// more, since a card that runs full moves textures into the PC's memory.
fn budget(set: Option<u64>, spare: Option<u64>, in_use: u64) -> u64 {
    if let Some(bytes) = set {
        return bytes;
    }
    let (floor, ceiling) = (FLOOR_MB << 20, CEILING_MB << 20);
    match spare {
        // (What the structures take more is taken from what is spare.)
        Some(spare) if spare > SPARE => (in_use.max(floor) + (spare - SPARE)).min(ceiling),
        // Little to spare: no more than they have. (Not less either: a
        // budget that fell as they took their share would give it up again.)
        Some(spare) if spare >= SPARE / 2 => in_use.clamp(floor, ceiling),
        // The card is nearly full, of other things.
        _ => floor,
    }
}

fn top_flags() -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS {
    static FAST: OnceLock<bool> = OnceLock::new();
    if *FAST.get_or_init(|| std::env::var_os("VICTORY_RAY_TOP").is_some_and(|v| v == "fast")) {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD
    } else {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
    }
}

/// The passes: `mirror` of a top-level structure of the title's,
/// `triangles` of a bottom level's triangle nodes, `built` after the host's
/// structure of them is built.
///
/// Title memory is read as the translated programs read it: the directory's
/// entry of the address's 64 KiB page names the copy and the page's place in
/// it (`victory_shader::emit::SLOT_MEMORY`); the copies' views are a run of
/// the list's view heap. A page without a copy reads zeros.
///
/// The structures (`docs/fork-ray-tracing.md`): a header of 16 dwords
/// (dword 0 the version 6 and no marks for a top level, 3 the instances, 12
/// the root's node pointer, 13 where the instances begin); an instance of 128
/// bytes whose dword 14 is the node its walk begins at (bit 30: of the static
/// world), 15 the bottom level's address in 256-byte units, 16 to 27 the
/// matrix into the bottom level's space and 29 the pointer of its parent box
/// node; a node pointer is the kind in three bits (4 a box node of 16-bit
/// floats, 5 one of 32-bit floats, 6 an instance) and the node's offset in
/// 8-byte units of 64-byte nodes; a box node is four child pointers and four
/// boxes, minimum then maximum; a triangle node is four vertices of three
/// floats (`victory_shader::bvh`).
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=12, b0), SRV(t0), DescriptorTable(UAV(u0, space=1, numDescriptors=4096, flags=DESCRIPTORS_VOLATILE)), UAV(u0), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5)"
cbuffer Set : register(b0) {
    // The structure of the title's: a top level (mirror) or a bottom level
    // (triangles).
    uint top_lo; uint top_hi;
    // Instances the host's structure has room for (0: only the root is
    // written); the bottom level's triangle nodes.
    uint capacity;
    // Which of the roots this structure is; where the bottom level's
    // triangle nodes begin.
    uint slot;
    // The unit cube's structure; the host's structure of the bottom level.
    uint cube_lo; uint cube_hi;
    // Bit 0: an instance without a finite box is left out. Bit 1: it is
    // switched off in the title's structure. Bit 2: no instances are
    // written. Bit 3: bottom levels the host has triangles of are used.
    // Bit 4: no ray enters a box whose minimum is above its maximum.
    // Bit 5: an instance whose matrix flattens every ray is left out.
    uint flags;
    // Another number for every mirror, never 0.
    uint epoch;
    // The bottom level's place in the table, and where its vertices go.
    uint entry; uint vertex_at;
    // The frame, for the table's entries a mirror finds.
    uint frame; uint unused1;
};
ByteAddressBuffer directory : register(t0);
RWByteAddressBuffer copies[4096] : register(u0, space1);
// The host's instances (mirror); the vertices (triangles).
RWByteAddressBuffer instances : register(u0);
RWByteAddressBuffer roots : register(u1);
RWByteAddressBuffer notes : register(u2);
RWByteAddressBuffer counts : register(u3);
// The bottom levels the host knows, 32 dwords each: the key (the address
// in 256-byte units; 0: none), the host's structure (two dwords, 0: none),
// 1 once that structure holds the triangles the header stood for, then the
// header's 16 dwords, then the frame a mirror last found the entry in, then
// the number of the taking of its triangles that found memory missing.
// (The dword after the structure: 2 when the host is to take them again.)
RWByteAddressBuffer table : register(u4);
// Per mirror, which instance stands for a bottom level under a matrix.
RWByteAddressBuffer claims : register(u5);
#define TABLE 32768
#define TABLE_SHIFT 17
#define PROBES 16
#define CLAIMS 16384
#define WANTED 256
#define COUNTS 16
#define RECORDS 32
#define RECORDS_AT 21504
#define SOME_AT 22528
#define LACK_AT 22784
#define DUMP_AT 23040
#define LEAF_AT 24192

// Four dwords of title memory at `offset` from an address.
uint4 words_at(uint lo, uint hi, uint offset) {
    uint low = lo + offset;
    uint high = hi + (low < lo ? 1u : 0u);
    uint page = min((low >> 16) | (high << 16), 0x1FFFFFu);
    uint2 where = directory.Load2(page * 8);
    return copies[NonUniformResourceIndex(where.x & 0x7FFFFFFFu)].Load4(where.y + (low & 0xFFFFu));
}
// From the structure.
uint4 words(uint offset) { return words_at(top_lo, top_hi, offset); }
// Whether the card has a copy of title memory there (without one it reads
// zeros, which say nothing of what the title has).
bool there_at(uint lo, uint hi, uint offset) {
    uint low = lo + offset;
    uint high = hi + (low < lo ? 1u : 0u);
    uint page = min((low >> 16) | (high << 16), 0x1FFFFFu);
    return (directory.Load(page * 8) & 0x7FFFFFFFu) != 0;
}

// (Bits, not comparisons of floats: the compiler takes a NaN for impossible.)
bool is_nan(float x) { return (asuint(x) & 0x7FFFFFFFu) > 0x7F800000u; }
// Finite and below 1e30.
bool bounded(float3 v) {
    uint3 bits = asuint(v) & 0x7FFFFFFFu;
    return all(bits < 0x7149F2CAu);
}

// Switches a box of the title's off: a NaN for its minimum x, the dword at
// `offset` of a box of 32-bit floats or its low half of one of 16-bit
// floats. False where the page takes no stores.
bool switch_off(uint offset, bool halves) {
    uint low = top_lo + offset;
    uint high = top_hi + (low < top_lo ? 1u : 0u);
    uint page = min((low >> 16) | (high << 16), 0x1FFFFFu);
    uint2 where = directory.Load2(page * 8);
    if (where.x == 0 || (where.x & 0x80000000u) != 0) {
        return false;
    }
    uint at = where.y + (low & 0xFFFFu);
    if (halves) {
        uint was = copies[NonUniformResourceIndex(where.x)].Load(at);
        copies[NonUniformResourceIndex(where.x)].Store(at, (was & 0xFFFF0000u) | 0x7E00u);
    } else {
        copies[NonUniformResourceIndex(where.x)].Store(at, 0x7FC00000u);
    }
    return true;
}

// An instance of the host's: the rows of its matrix, its bottom level, and
// the numbers a walk reads of it (of a bottom level of triangles: as its id
// the index of the first triangle node, and as its contribution the low
// bits of the bottom level's address in 256-byte units, which a check
// tells a triangle node of the title's by).
void put_rows(uint i, float4 x, float4 y, float4 z, uint2 bottom, uint id, uint where) {
    if (flags & 4) {
        return;
    }
    uint at = i * 64;
    instances.Store4(at, asuint(x));
    instances.Store4(at + 16, asuint(y));
    instances.Store4(at + 32, asuint(z));
    // Every mask bit; both sides of a triangle.
    instances.Store4(at + 48, uint4(0xFF000000u | (id & 0xFFFFFFu), 0x01000000u | (where & 0xFFFFFFu), bottom));
}

// The unit cube from `low`, `size` wide. `why` it is a box and not the
// bottom level's triangles, as the instance's id, which the walks count
// their box candidates by: 0 the host has no structure of the bottom level
// yet, 1 its header is none the host makes one of, 2 no memory for one,
// 3 anything else (a walk that begins at a triangle node, a matrix that
// does not turn back), 4 a box of the node its walk begins at, 5 a box
// around everything.
void put(uint i, float3 low, float3 size, uint why) {
    put_rows(i, float4(size.x, 0, 0, low.x), float4(0, size.y, 0, low.y), float4(0, 0, size.z, low.z), uint2(cube_lo, cube_hi), why, 0);
}

void none(uint i) {
    if (flags & 4) {
        return;
    }
    uint at = i * 64;
    instances.Store4(at, 0);
    instances.Store4(at + 16, 0);
    instances.Store4(at + 32, 0);
    instances.Store4(at + 48, 0);
}

void count(uint which) {
    uint was;
    notes.InterlockedAdd(slot * 64 + 4 * which, 1, was);
}
// Eight more counts per structure, behind the walks' counts. Instances left
// out: 0 the node its walk begins at has no copy on the card, 1 that node
// is a triangle node without a triangle. Of the instances that are a box
// around everything, why: 2 a child of the box node its walk begins at has
// a box without bounds, 3 its walk begins at a node that is neither a box
// nor a triangle node, 4 its matrix does not turn back; and what its own
// box in the tree was: 5 none (its parent does not name it), 6 upside
// down, 7 without bounds.
void count_why(uint which) {
    uint was;
    notes.InterlockedAdd(384 + slot * 32 + 4 * which, 1, was);
}
// Instances whose walk begins at triangle 2 or 3 of a node, counted.
void count_leaf() {
    uint was;
    notes.InterlockedAdd(LEAF_AT + 80, 1, was);
}
// Asks the host for the 64 KiB page of title memory at `offset` from an
// address, which has no copy on the card (one of 64 places, another with
// every mirror: what loses its place to another page is asked for by the
// next).
void lack(uint lo, uint hi, uint offset) {
    uint low = lo + offset;
    uint high = hi + (low < lo ? 1u : 0u);
    uint page = (low >> 16) | (high << 16);
    notes.Store(LACK_AT + 4 * ((page + epoch) & 63u), page);
}

// Whether instance `j` of the title's has the bottom level and the matrix
// (dwords 15 to 27) of the one at `at`.
bool same(uint at, uint j, uint instances_at) {
    uint other = instances_at + 128 * j;
    return words(at + 48).w == words(other + 48).w
        && all(words(at + 64) == words(other + 64))
        && all(words(at + 80) == words(other + 80))
        && all(words(at + 96) == words(other + 96));
}

// Whether instance `i` at `at` is the one that stands for its bottom
// level under its matrix in this mirror: the title's builder opens big
// bottom levels up into several instances of their parts, and the host has
// all of the bottom level's triangles behind each.
bool stands(uint i, uint at, uint instances_at) {
    uint4 a = words(at + 64), b = words(at + 80), c = words(at + 96);
    uint h = words(at + 48).w;
    h = (h ^ a.x) * 0x01000193u; h = (h ^ a.y) * 0x01000193u; h = (h ^ a.z) * 0x01000193u; h = (h ^ a.w) * 0x01000193u;
    h = (h ^ b.x) * 0x01000193u; h = (h ^ b.y) * 0x01000193u; h = (h ^ b.z) * 0x01000193u; h = (h ^ b.w) * 0x01000193u;
    h = (h ^ c.x) * 0x01000193u; h = (h ^ c.y) * 0x01000193u; h = (h ^ c.z) * 0x01000193u; h = (h ^ c.w) * 0x01000193u;
    h ^= h >> 15;
    uint mine = (epoch << 17) | i;
    for (uint probe = 0; probe < 16; probe++) {
        uint place = ((h + probe) & (CLAIMS - 1)) * 4;
        uint there = claims.Load(place);
        if ((there >> 17) != epoch) {
            // (What an earlier mirror left.)
            uint was;
            claims.InterlockedCompareExchange(place, there, mine, was);
            if (was == there) {
                return true;
            }
            there = was;
        }
        if (there == mine) {
            return true;
        }
        if ((there >> 17) == epoch && same(at, there & 0x1FFFFu, instances_at)) {
            return false;
        }
    }
    // No place: one more of the same does no harm.
    return true;
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void mirror(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    uint4 head = words(0);
    uint4 last = words(48);
    // A top level whose root is a box node.
    bool top = head.x == 6 && (last.x & 6) == 4;
    uint instances_there = top ? head.w : 0;
    bool fits = instances_there <= capacity;
    if (i == 0) {
        uint low = top_lo + ((last.x >> 3) << 6);
        uint high = top_hi + (low < top_lo ? 1u : 0u);
        // For the walking programs (`victory_shader::emit`, `walk.rs`): the
        // root's address, its node pointer, the first instance's node and
        // the header's address. None while the host's structure does not
        // hold every instance: a walk of the host's would miss the others.
        bool whole = top && fits && !(flags & 4);
        roots.Store4(slot * 16, whole ? uint4((low >> 6) | (high << 26), last.x, last.y >> 6, (top_lo >> 6) | (top_hi << 26)) : 0);
        if (capacity != 0) {
            notes.Store4(slot * 64, uint4(head.x, instances_there, last.x, capacity));
            count(4);
        }
        // What the walking programs counted, taken out of their buffer.
        for (uint n = 0; n < COUNTS; n++) {
            uint was, before;
            counts.InterlockedExchange(4 * n, 0, was);
            notes.InterlockedAdd(256 + 8 * n, was, before);
            if (before + was < before) {
                notes.InterlockedAdd(260 + 8 * n, 1, before);
            }
            if (n == 6 && was != 0) {
                // What a check did not find, as the programs recorded it.
                for (uint r = 0; r < 2 * RECORDS; r++) {
                    notes.Store4(RECORDS_AT + 16 * r, counts.Load4(4 * COUNTS + 16 * r));
                }
                // And what the first of them name, as the card has it.
                for (uint d = 0; d < 4; d++) {
                    uint4 rec = counts.Load4(4 * COUNTS + 32 * d);
                    uint to = DUMP_AT + 288 * d;
                    uint ilo = rec.x << 6, ihi = rec.x >> 26;
                    uint tlo = rec.y << 6, thi = rec.y >> 26;
                    uint key = words_at(ilo, ihi, 48).w;
                    uint blo = key << 8, bhi = key >> 24;
                    notes.Store4(to, uint4(rec.xyz, 0));
                    uint k;
                    for (k = 0; k < 8; k++) {
                        notes.Store4(to + 16 + 16 * k, words_at(ilo, ihi, 16 * k));
                    }
                    for (k = 0; k < 4; k++) {
                        notes.Store4(to + 144 + 16 * k, words_at(tlo, thi, 16 * k));
                        notes.Store4(to + 208 + 16 * k, words_at(blo, bhi, 16 * k));
                    }
                    uint ipage = min((ilo >> 16) | (ihi << 16), 0x1FFFFFu), tpage = min((tlo >> 16) | (thi << 16), 0x1FFFFFu), bpage = min((blo >> 16) | (bhi << 16), 0x1FFFFFu);
                    notes.Store4(to + 272, uint4(directory.Load(ipage * 8), directory.Load(tpage * 8), directory.Load(bpage * 8), key));
                }
            }
        }
    }
    if (i >= capacity) {
        return;
    }
    if (!fits) {
        // No room for all of them: one box around everything, so that
        // every ray is answered "at once" and nothing is left out.
        if (i == 0) {
            put(0, -1e9, 2e9, 5);
            count(8);
        } else {
            none(i);
        }
        return;
    }
    if (i >= instances_there) {
        none(i);
        return;
    }
    uint at = last.y + 128 * i;
    // (An instance that gives no parent, 0, is one its parent does not
    // name, below.)
    uint parent = words(at + 112).y;
    // Where the instance's walk begins: a node of its bottom level. What a
    // box node there has for children says where anything it holds lies, in
    // the bottom level's own space; without a child no ray finds anything
    // (a child whose pointer is none or 0 is not gone to, one whose box is
    // switched off is not entered).
    uint4 link = words(at + 48);
    // (Thirty bits: the title's loop goes by them all. Bit 29 is clear in
    // every sound record; in one written over with other data it is as
    // likely set, and the walk then begins half a gigabyte further on. With
    // 29 bits the mirror looked at another node than the walk tests: one
    // bottom level under many instances, left out or boxed by the wrong
    // node, was a sixth of all triangles hit, run rb-v2.)
    uint begins = link.z & 0x3FFFFFFFu;
    uint key = link.w;
    uint lo = key << 8, hi = key >> 24;
    bool boxed = (begins & 6) == 4;
    bool nothing = begins == 0x3FFFFFFFu;
    float3 in_low = 1e30, in_high = -1e30;
    bool in_sound = true;

    // Whether the card has a copy of the node the walk begins at (a box
    // node of 32-bit floats is two nodes long). Without one a walk reads
    // zeros there: a box node without children, a triangle without size, an
    // instance no ray's mask takes. So the instance holds nothing for now
    // (below, where the host has no triangles of it either), and the host
    // is asked for the page.
    // (The node's address: 64 bytes for every 8 of the pointer, 33 bits.)
    uint begins_at = (begins >> 3) << 6;
    uint nlo = lo + begins_at;
    uint nhi = hi + (begins >> 29) + (nlo < lo ? 1u : 0u);
    bool start_there = there_at(nlo, nhi, 0) && there_at(nlo, nhi, (begins & 7) == 5 ? 124 : 60);
    if (!start_there) {
        in_sound = false;
    }
    if (!nothing && boxed && start_there) {
        uint4 kids = words_at(nlo, nhi, 0);
        bool some = false;
        for (uint c = 0; c < 4; c++) {
            uint kid = kids[c];
            float3 a = 0, b = 0;
            if ((begins & 7) == 5) {
                a = asfloat(words_at(nlo, nhi, 16 + 24 * c).xyz);
                b = asfloat(words_at(nlo, nhi, 24 + 24 * c).yzw);
            } else {
                uint3 halves = words_at(nlo, nhi, 16 + 12 * c).xyz;
                a = f16tof32(uint3(halves.x, halves.x >> 16, halves.y) & 0xFFFFu);
                b = f16tof32(uint3(halves.y >> 16, halves.z, halves.z >> 16) & 0xFFFFu);
            }
            // (A box with its minimum above its maximum is entered as the
            // box with the corners swapped, unless the node test is told
            // that no ray enters it: bit 4.)
            if (kid == 0xFFFFFFFFu || kid == 0 || is_nan(a.x) || (any(a > b) && (flags & 16))) {
                continue;
            }
            some = true;
            float3 least_of = min(a, b), most_of = max(a, b);
            if (!bounded(least_of) || !bounded(most_of)) {
                in_sound = false;
            }
            in_low = min(in_low, least_of);
            in_high = max(in_high, most_of);
        }
        nothing = !some;
    }
    if (nothing) {
        none(i);
        count(13);
        return;
    }
    // A walk that begins at a triangle node finds what it finds among that
    // node's vertices: the triangle its pointer names, and the one after it
    // where the node is marked as two. The pointer's kind says which
    // (`victory_shader::bvh`, `TRIANGLE_VERTICES`): triangles 0 and 1 are of
    // the node's vertices 0 to 3, triangles 2 and 3 of its vertices 2, 3, 4
    // and 0. (Judged by the first four vertices alone, an instance whose walk
    // begins at triangle 2 of a node without triangles 0 and 1 was left out,
    // and every ray that hit it lacked it: 25 instances of one such node were
    // a third of all triangles hit, run xm-v1. The title keeps data of its
    // own in the fifth vertex's bytes of a node of one or two triangles;
    // read as a vertex that is a point near the origin, which is what the
    // node test makes of it too.)
    // A triangle needs three vertices that are numbers (the triangle test
    // misses with a NaN anywhere, and a triangle that is not there has
    // them): with fewer the walk finds nothing. A vertex may be a number
    // without bounds, though: the title has triangle nodes with vertices of
    // 1e30 and more that walks do hit (one such node under 48 instances in
    // some runs of the opening; left out, a check missed a fifth of all
    // triangles hit, run hc-v3). So the box is around the vertices as far
    // as 1e9 goes, which holds whatever of the triangle a ray can come to.
    bool leafed = false, leaf_empty = false;
    if ((begins & 4) == 0 && start_there) {
        uint4 n0 = words_at(nlo, nhi, 0), n1 = words_at(nlo, nhi, 16), n2 = words_at(nlo, nhi, 32);
        uint4 n3 = words_at(nlo, nhi, 48);
        float3 v[5] = { asfloat(n0.xyz), asfloat(uint3(n0.w, n1.xy)), asfloat(uint3(n1.zw, n2.x)), asfloat(n2.yzw), asfloat(n3.xyz) };
        uint from = (begins & 2) != 0 ? 2 : 0;
        uint real = 0;
        for (uint n = 0; n < 4; n++) {
            float3 vertex = v[(from + n) % 5];
            if (!is_nan(vertex.x) && !is_nan(vertex.y) && !is_nan(vertex.z)) {
                float3 near = clamp(vertex, -1e9, 1e9);
                in_low = min(in_low, near);
                in_high = max(in_high, near);
                real++;
            }
        }
        leafed = real >= 3;
        leaf_empty = !leafed;
        if (from != 0) {
            // For the log: such a node, as the card has it.
            notes.Store4(LEAF_AT, uint4(key, begins, i, real));
            notes.Store4(LEAF_AT + 16, n0);
            notes.Store4(LEAF_AT + 32, n1);
            notes.Store4(LEAF_AT + 48, n2);
            notes.Store4(LEAF_AT + 64, n3);
            count_leaf();
        }
    }
    uint kind = parent & 7;
    uint node = (parent >> 3) << 6;
    uint4 children = words(node);
    uint mine = ((at >> 6) << 3) | 6;
    uint child = children.x == mine ? 0 : children.y == mine ? 1 : children.z == mine ? 2 : children.w == mine ? 3 : 4;
    float3 least = 0, most = 0;
    if (kind == 5) {
        least = asfloat(words(node + 16 + 24 * child).xyz);
        most = asfloat(words(node + 24 + 24 * child).yzw);
    } else {
        uint3 halves = words(node + 16 + 12 * child).xyz;
        least = f16tof32(uint3(halves.x, halves.x >> 16, halves.y) & 0xFFFFu);
        most = f16tof32(uint3(halves.y >> 16, halves.z, halves.z >> 16) & 0xFFFFu);
    }
    bool named = child < 4 && (kind == 4 || kind == 5);
    if (!named) {
        // The node it gives for its parent does not name it, so its box in
        // the tree is not known. Walks do come to it (some forty instances
        // of the opening's smaller top level are such, big pieces of the
        // static world among them: left out, a check missed a third of all
        // triangles hit, run hw-v8): it is its triangles, or the box of the
        // node its walk begins at.
        count(14);
    }
    if (named && is_nan(least.x)) {
        // Switched off: no ray enters it.
        none(i);
        count(7);
        return;
    }
    // Its minimum above its maximum ("from the largest number to the
    // smallest", as the title's builder has it for 500 instances of the
    // opening that do hold things): entered by no ray, or by every ray, as
    // the node test is told (`victory_shader::bvh`, `upside_down_misses`).
    bool upside_down = named && any(least > most);
    if (upside_down) {
        count(15);
        if (flags & 16) {
            none(i);
            return;
        }
    }
    // Out of the bottom level's own space: the inverse of the matrix the
    // walk goes into it by (dwords 16 to 18 what is added, 19 to 27 the
    // rows).
    float3 moved = asfloat(words(at + 64).xyz);
    float3 r0 = asfloat(words(at + 76).xyz), r1 = asfloat(words(at + 88).xyz), r2 = asfloat(words(at + 100).xyz);
    if (link.z & 0x80000000u) {
        // The title's loop does not read the rows of such an instance: it
        // only adds.
        r0 = float3(1, 0, 0);
        r1 = float3(0, 1, 0);
        r2 = float3(0, 0, 1);
    }
    float det = dot(r0, cross(r1, r2));
    uint det_size = asuint(det) & 0x7FFFFFFFu;
    // (A determinant that is a number, and not too small to divide by.)
    bool turns = det_size > 0x00800000u && det_size < 0x7F800000u;
    float3 c0 = cross(r1, r2) / det, c1 = cross(r2, r0) / det, c2 = cross(r0, r1) / det;
    float3 back = -(c0 * moved.x + c1 * moved.y + c2 * moved.z);
    bool out_sound = turns && bounded(c0) && bounded(c1) && bounded(c2) && bounded(back);
    if ((flags & 32) && (!out_sound || !bounded(moved) || !bounded(r0) || !bounded(r1) || !bounded(r2) || (begins & 6) == 6)) {
        // A matrix that flattens every ray, or sends it nowhere, or one
        // that does not turn back within numbers (a box around everything
        // otherwise, one or two in some scenes: `VICTORY_RAY_FLAT=drop`).
        // Likewise an instance whose walk begins at what is neither a box
        // nor a triangle node (an instance node or a procedural one, kinds 6
        // and 7: no bottom level begins so; 7 to 18 instances in some runs
        // of the opening, records with 0x7F7FFFFF for a pointer among them,
        // each a box around everything otherwise: run hc-c5). Here these are the instances of bottom
        // levels whose header another structure was written over, the
        // overlapping structures of `docs/fork-ray-tracing.md`: the title's
        // builder takes the numbers there for how the bottom level is
        // scaled. 470 instances of one bottom level in the opening, each a
        // box around everything, which every ray pays for. What a walk
        // finds in them is not a hit one could name (all rays become one
        // line through the model), but the title's loop may find things
        // there all the same: left out only when asked.
        none(i);
        count(13);
        return;
    }
    // A bottom level the host has the triangles of: those. (And whose walk
    // begins at a box node: a walk of the host's answers the test of that
    // node with the triangle node it found.)
    uint why = 3;
    if ((flags & 8) && boxed && there_at(lo, hi, 0)) {
        why = 0;
        uint4 h0 = words_at(lo, hi, 0), h1 = words_at(lo, hi, 16), h2 = words_at(lo, hi, 32), h3 = words_at(lo, hi, 48);
        bool known = false;
        uint2 bottom = 0;
        uint first = (key * 0x9E3779B1u) >> TABLE_SHIFT;
        for (uint probe = 0; probe < PROBES; probe++) {
            uint e = ((first + probe) & (TABLE - 1)) * 128;
            uint4 is = table.Load4(e);
            if (is.x == 0) {
                break;
            }
            if (is.x == key && all(table.Load4(e + 16) == h0) && all(table.Load4(e + 32) == h1)
                && all(table.Load4(e + 48) == h2) && all(table.Load4(e + 64) == h3)) {
                known = true;
                if (is.w == 1) {
                    bottom = is.yz;
                    why = 3;
                } else {
                    why = min(table.Load(e + 88), 2u);
                }
                // (Still walked: the host keeps what it has of it.)
                if (table.Load(e + 80) != frame) {
                    table.Store(e + 80, frame);
                }
                break;
            }
        }
        if (!known) {
            // Told to the host: the header, for a structure of its own.
            uint n;
            notes.InterlockedAdd(512, 1, n);
            if (n < WANTED) {
                uint to = 1024 + 80 * n;
                notes.Store4(to + 16, h0);
                notes.Store4(to + 32, h1);
                notes.Store4(to + 48, h2);
                notes.Store4(to + 64, h3);
                notes.Store(to, key);
            }
        }
        // (The triangle nodes' index is the host's instance's id: 24 bits.)
        uint leaves = h3.y >> 6;
        if (any(bottom != 0) && out_sound && leaves < 0x1000000u) {
            if (stands(i, at, last.y)) {
                put_rows(i, float4(c0.x, c1.x, c2.x, back.x), float4(c0.y, c1.y, c2.y, back.y), float4(c0.z, c1.z, c2.z, back.z), bottom, leaves, key);
                count(11);
            } else {
                none(i);
                count(12);
            }
            return;
        }
    }
    if (!start_there || leaf_empty) {
        if (!start_there) {
            lack(nlo, nhi, 0);
            lack(nlo, nhi, 124);
        }
        none(i);
        count(13);
        count_why(start_there ? 1 : 0);
        return;
    }
    if (!named || upside_down || !bounded(least) || !bounded(most)) {
        // Nearly every ray enters it, or nothing says which. (Nested: this
        // language evaluates both sides of an "and".)
        if (named && (flags & 2)) {
            if (switch_off(node + 16 + (kind == 5 ? 24 : 12) * child, kind == 4)) {
                none(i);
                count(10);
                return;
            }
        }
        count(6);
        if (((boxed && in_sound) || leafed) && out_sound) {
            // What it holds lies in the boxes of the node its walk begins
            // at (or among that node's vertices): the box around those, out
            // of the bottom level's space, a little wider.
            float3 wide = in_high - in_low;
            float3 extra = 1e-3 * max(wide.x, max(wide.y, wide.z)) + 1e-5 * max(abs(in_low), abs(in_high)) + 1e-6;
            float3 from = in_low - extra, to = wide + 2 * extra;
            float3 origin = c0 * from.x + c1 * from.y + c2 * from.z + back;
            put_rows(i, float4(c0.x * to.x, c1.x * to.y, c2.x * to.z, origin.x), float4(c0.y * to.x, c1.y * to.y, c2.y * to.z, origin.y),
                float4(c0.z * to.x, c1.z * to.y, c2.z * to.z, origin.z), uint2(cube_lo, cube_hi), 4, 0);
            count(9);
            return;
        }
        count_why(!out_sound ? 4 : boxed ? 2 : 3);
        count_why(!named ? 5 : upside_down ? 6 : 7);
        // Some of them, for the log: the bottom level, where the walk
        // begins, whether the header has a copy, and which top level.
        notes.Store4(SOME_AT + 16 * (i & 15), uint4(key, begins, there_at(lo, hi, 0) ? 1 : 0, slot + 1));
        if (flags & 1) {
            none(i);
        } else {
            put(i, -1e9, 2e9, 5);
        }
        return;
    }
    float3 low = least, high = most;
    // A little wider: the host's arithmetic is not the node test's, and a
    // box without thickness has no matrix.
    float3 more = 0.01 + 0.001 * (high - low) + 1e-5 * max(abs(low), abs(high));
    put(i, low - more, high - low + 2 * more, why);
    count(5);
}

// The triangles of a bottom level of the title's, for a structure of the
// host's: of each triangle node its vertices 0, 1, 2 and 1, 3, 2 (a node
// holds one triangle or two; the vertices of one that is not there are not
// numbers, and the host leaves such a triangle out). Thread 0 notes in the
// table whether the header is still the one the host saw.
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void triangles(uint3 id : SV_DispatchThreadID) {
    uint k = id.x;
    if (k == 0) {
        uint e = entry * 128;
        bool is = all(table.Load4(e + 16) == words(0)) && all(table.Load4(e + 32) == words(16))
            && all(table.Load4(e + 48) == words(32)) && all(table.Load4(e + 64) == words(48));
        table.Store(e + 12, is && there_at(top_lo, top_hi, 0) ? 1 : 0);
    }
    if (k >= capacity) {
        return;
    }
    uint at = slot + 64 * k;
    if (!there_at(top_lo, top_hi, at) || !there_at(top_lo, top_hi, at + 60)) {
        // No copy of this node on the card: what would be taken is zeros.
        // Said in the entry (with this taking's number), and the host asks
        // for the memory and takes the triangles again.
        table.Store(entry * 128 + 84, epoch);
    }
    uint4 a = words(at), b = words(at + 16), c = words(at + 32);
    uint3 v0 = a.xyz, v1 = uint3(a.w, b.xy), v2 = uint3(b.zw, c.x), v3 = c.yzw;
    // (The title's loop tests the second triangle of a node marked as two.)
    bool two = (words(at + 48).x & 0x80u) != 0;
    bool first = bounded(asfloat(v0)) && bounded(asfloat(v1)) && bounded(asfloat(v2));
    bool second = two && bounded(asfloat(v1)) && bounded(asfloat(v3)) && bounded(asfloat(v2));
    uint to = vertex_at + 72 * k;
    instances.Store3(to, first ? v0 : 0x7FC00000u);
    instances.Store3(to + 12, v1);
    instances.Store3(to + 24, v2);
    instances.Store3(to + 36, second ? v1 : 0x7FC00000u);
    instances.Store3(to + 48, v3);
    instances.Store3(to + 60, v2);
}

// After the host's structure of a bottom level is built: it is there for
// the mirrors, if its triangles were the header's.
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void built(uint3 id : SV_DispatchThreadID) {
    uint e = entry * 128;
    if (table.Load(e + 12) == 1) {
        if (table.Load(e + 84) != epoch) {
            table.Store2(e + 4, uint2(cube_lo, cube_hi));
        } else {
            // Not whole: to be taken again.
            table.Store(e + 12, 2);
        }
    }
}
"#;

/// The passes, the cube and the buffers every list shares.
struct Pass {
    root: ID3D12RootSignature,
    mirror: ID3D12PipelineState,
    triangles: ID3D12PipelineState,
    built: ID3D12PipelineState,
    /// The unit cube's structure, built.
    cube: ID3D12Resource,
    /// Where the roots lie, for the walking programs (`SLOT_RAY_ROOTS`).
    roots: ID3D12Resource,
    /// What the walking programs count (`SLOT_RAY_COUNTS`).
    counts: ID3D12Resource,
    /// What the passes note, in memory the CPU reads: [`NOTE`] dwords per
    /// structure, the counts taken out of `counts` as 64-bit sums, and the
    /// bottom levels a mirror did not find in the table.
    notes: (ID3D12Resource, *mut u32),
    /// The bottom levels the host knows ([`ENTRY`] dwords each: the key,
    /// the host's structure, whether that is right, the header), in memory
    /// the CPU writes new entries to; and which instance stands for a bottom
    /// level in a mirror.
    table: (ID3D12Resource, *mut u32),
    claims: ID3D12Resource,
}

/// The host's structure of one of the title's top levels.
struct Top {
    /// The frame a dispatch last named it in.
    seen: u64,
    /// Another number whenever the place is given to another structure or
    /// its buffers are made again.
    generation: u64,
    target: Target,
}

/// What a mirror is made of and into: the title's structure, and the
/// buffers of the host's.
#[derive(Clone)]
struct Target {
    address: u64,
    capacity: u32,
    instances: ID3D12Resource,
    structure: ID3D12Resource,
    scratch: ID3D12Resource,
}

impl std::ops::Deref for Top {
    type Target = Target;
    fn deref(&self) -> &Target {
        &self.target
    }
}

/// What a list leaves to its submission ([`at_submission`]), where the
/// order of the lists is known (they are recorded on many threads).
///
/// A mirror is good until something stores into the title's structures: the
/// title builds them once a frame, and a dozen lists walk them after that,
/// each of which made its mirrors anew (13 a frame in the opening and in the
/// city, 0.27 ms of the card each: run hc-m4 against hc-m1). So the mirrors
/// a list needs ahead of its first walk, with no store of its own before
/// it, are not recorded into it: they go into the list's prelude at its
/// submission, and only where no list sent since the last mirror of that
/// structure stored by address, took triangles for the host's structures or
/// made mirrors of its own in its middle, and that mirror was of this frame
/// (the mirrors also say which bottom levels are still walked, and tell of
/// new ones: once a frame is enough for both).
#[derive(Default)]
pub(crate) struct AtSubmission {
    first: Option<First>,
    /// The list stores by address, takes triangles or mirrors in its middle.
    spoils: bool,
}

/// The mirrors ahead of a list's walks, while nothing in the list stores.
struct First {
    /// The place, the structure with the generation of the host's buffers
    /// (none: the place's root is cleared), and the mirror's number.
    work: Vec<(usize, Option<(Target, u64)>, u32)>,
    directory: u64,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    heap: ID3D12DescriptorHeap,
    flags: u32,
    tick: u32,
    frame: u64,
}

// SAFETY: D3D12 objects are free-threaded; the rest is plain data.
unsafe impl Send for AtSubmission {}

impl AtSubmission {
    /// The list stores into title memory by address (a structure, maybe).
    pub(crate) fn spoil(&mut self) {
        self.spoils = true;
    }
}

/// What the host's structure in a place holds, in the order the lists run.
#[derive(Clone, Copy, PartialEq, Default)]
enum Held {
    /// Not known: something stored since.
    #[default]
    Unknown,
    /// Its root is cleared.
    Cleared,
    /// The mirror of the title's structure at an address, of a generation
    /// of the host's buffers, made in a frame.
    Mirrored(u64, u64, u64),
}

/// Unless `VICTORY_RAY_MIRRORS=held`: every list makes its mirrors itself.
///
/// Off unless asked for: with it 7 of 12 mirrors a frame are not made (2 ms
/// of the card), and the check (`VICTORY_HW_RT_VERIFY=1`) then lacked 1.3 to
/// 4.4 % of the triangles hit against 0.8 to 0.9 % without it in the same
/// scene (runs hc-v8, hc-v9). The tree this began from lacks 1.0 to 5.5 %
/// there (hc-bv2), so that is not told apart from the scene's own
/// variation; until it is, the mirrors are made as before
/// (docs/hw-rt-city.md).
fn mirrors_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAY_MIRRORS").is_none_or(|v| v != "held"))
}

/// The mirrors to record into a list's prelude ([`at_submission`]).
pub(crate) struct Due<'a> {
    first: &'a First,
    work: Vec<(usize, Option<&'a Target>, u32)>,
}

/// At a list's submission, in the order the lists run: which of the mirrors
/// it left for now are to be made (the others still hold), and what the list
/// does to those made before it is noted. None: nothing to record.
pub(crate) fn at_submission(at: &AtSubmission) -> Option<Due<'_>> {
    if at.first.is_none() && !at.spoils {
        return None;
    }
    let mut guard = RAYS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(rays)) = guard.as_mut() else { return None };
    let mut due = None;
    if let Some(first) = &at.first {
        let mut work: Vec<(usize, Option<&Target>, u32)> = Vec::new();
        for (slot, target, number) in &first.work {
            let want = match target {
                Some((target, generation)) => Held::Mirrored(target.address, *generation, first.frame),
                None => Held::Cleared,
            };
            if rays.held[*slot] == want {
                rays.stats.kept += u64::from(target.is_some());
                continue;
            }
            rays.held[*slot] = want;
            rays.stats.mirrors += u64::from(target.is_some());
            work.push((*slot, target.as_ref().map(|t| &t.0), *number));
        }
        if !work.is_empty() {
            due = Some(Due { first, work });
        }
    }
    if at.spoils {
        rays.held = [Held::Unknown; ROOTS];
    }
    due
}

impl Due<'_> {
    /// Records the mirrors into `l`, an open list of ours that runs right
    /// ahead of the list they were left by.
    pub(crate) fn record(&self, l: &ID3D12GraphicsCommandList) {
        let guard = RAYS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(Some(rays)) = guard.as_ref() else { return };
        let first = self.first;
        // SAFETY: an open list; the heap is the one the list that follows
        // has set (it keeps it, and the buffers).
        unsafe { l.SetDescriptorHeaps(&[Some(first.heap.clone())]) };
        // (Each with the number it was given when the list was recorded.)
        for &(slot, target, number) in &self.work {
            record(l, &rays.pass, first.directory, first.table, &[(slot, target)], first.flags, (number, first.tick));
        }
    }
}

/// A bottom level the host was told of: the frame, and whether it was
/// looked at for a structure of the host's.
struct Seen {
    /// Its header when it was told of.
    header: [u32; 16],
    first: u64,
    entry: u32,
    decided: bool,
    /// Turned down for no memory: looked at again when some is given up.
    starved: bool,
    /// Its memory was asked for on the card ([`crate::memory::want`]): the
    /// frame after, its triangles are taken.
    wanted: bool,
    /// Its structure's place: the piece, where in it, the bytes.
    place: Option<(usize, u64, u64)>,
    /// The frame its triangles were taken in.
    taken: u64,
}

/// A piece of memory for structures, and what of it is free (where, bytes).
struct Arena {
    buffer: ID3D12Resource,
    free: Vec<(u64, u64)>,
}

impl Arena {
    fn take(&mut self, bytes: u64) -> Option<u64> {
        let n = self.free.iter().position(|&(_, len)| len >= bytes)?;
        let (at, len) = self.free[n];
        if len == bytes {
            self.free.remove(n);
        } else {
            self.free[n] = (at + bytes, len - bytes);
        }
        Some(at)
    }

    fn give(&mut self, at: u64, bytes: u64) {
        let n = self.free.partition_point(|&(start, _)| start < at);
        self.free.insert(n, (at, bytes));
        // Joined with what is free behind and before it.
        if n + 1 < self.free.len() && self.free[n].0 + self.free[n].1 == self.free[n + 1].0 {
            self.free[n].1 += self.free[n + 1].1;
            self.free.remove(n + 1);
        }
        if n > 0 && self.free[n - 1].0 + self.free[n - 1].1 == self.free[n].0 {
            self.free[n - 1].1 += self.free[n].1;
            self.free.remove(n);
        }
    }
}

/// Which entries of the table are taken. A bottom level has one of
/// [`PROBES`] entries from the one its key gives ([`table_place`]); the pass
/// looks along them for the key and ends its look at an entry that never
/// held one (a key of 0).
///
/// An entry given up reads [`GONE`] on the card, which a look goes past, and
/// is taken again by the next bottom level that comes to it. Where the entry
/// behind it never held a key, it is made such an entry again itself (and
/// those before it likewise): no look goes past it for anything, since what
/// lies further on was put there while every entry up to it was taken, and
/// an entry is only made empty when the one behind it is. So looks stay as
/// short as the table is full, whatever came and went.
#[derive(Default)]
struct Places {
    /// Per entry: [`Places::EMPTY`], [`Places::TAKEN`] or [`Places::LEFT`].
    state: Vec<u8>,
}

impl Places {
    const EMPTY: u8 = 0;
    const TAKEN: u8 = 1;
    const LEFT: u8 = 2;

    /// An entry for the bottom level with `key`; none while all its places
    /// are taken.
    fn take(&mut self, key: u32) -> Option<usize> {
        if self.state.is_empty() {
            self.state = vec![Self::EMPTY; TABLE];
        }
        let first = table_place(key);
        let entry = (0..PROBES).map(|p| (first + p) % TABLE).find(|&e| self.state[e] != Self::TAKEN)?;
        self.state[entry] = Self::TAKEN;
        Some(entry)
    }

    /// Gives `entry` up. The entries whose key is to read 0 again, in the
    /// order to write them (the last of a run first); `entry`'s own reads
    /// [`GONE`] if it is not among them.
    fn give(&mut self, entry: usize) -> Vec<usize> {
        let mut empty = Vec::new();
        if self.state.get(entry) != Some(&Self::TAKEN) {
            return empty;
        }
        self.state[entry] = Self::LEFT;
        if self.state[(entry + 1) % TABLE] != Self::EMPTY {
            return empty;
        }
        let mut e = entry;
        while self.state[e] == Self::LEFT {
            self.state[e] = Self::EMPTY;
            empty.push(e);
            e = (e + TABLE - 1) % TABLE;
        }
        empty
    }
}

/// The triangles of a bottom level to take and build a structure of.
struct Job {
    address: u64,
    /// Where its triangle nodes begin, and how many there are.
    from: u32,
    nodes: u32,
    entry: u32,
    /// The taking's number, never 0 (the pass's `epoch`).
    number: u32,
    /// The piece of memory its structure goes into, and where.
    arena: usize,
    to: u64,
    scratch: u64,
}

/// The host's structures of bottom levels.
#[derive(Default)]
struct Bottoms {
    /// By key (the address in 256-byte units).
    seen: HashMap<u32, Seen>,
    /// Table entries taken.
    places: Places,
    /// Bottom levels without a place in the table now (all of their
    /// [`PROBES`] taken), by key.
    placeless: std::collections::HashSet<u32>,
    /// Bytes of structures turned down for no memory since the last look
    /// for what to forget.
    short: u64,
    /// What is left of the card's budget, as last asked (none: not said).
    spare: Option<u64>,
    /// Structures given up early for want of memory ([`PRESSED`]).
    pressed: u64,
    /// The memory the structures are in, and the bytes of it in use.
    arenas: Vec<Arena>,
    bytes: u64,
    /// Bottom levels forgotten ([`UNWALKED`]), and their structures' bytes.
    gone: u64,
    gone_bytes: u64,
    /// Takings of triangles so far, and those done again for memory the
    /// card had no copy of.
    takings: u32,
    again: u64,
    /// Structures given up because the builder came to the bottom level
    /// again.
    stale: u64,
    /// Frames in which something walked, counted: what the mirrors write
    /// into the entries they find, and [`UNWALKED`] is counted in.
    tick: u64,
    /// Where a frame's triangles are taken to, and the builds' scratch
    /// memory: the buffer and its bytes.
    vertices: Option<(ID3D12Resource, u64)>,
    scratch: Option<(ID3D12Resource, u64)>,
    /// To record into the next list.
    jobs: Vec<Job>,
    epoch: u32,
    /// Structures recorded, their triangle nodes; bottom levels turned down
    /// (a header that is not a static one's, tellings of one without a
    /// place in the table, no memory left).
    built: u64,
    nodes: u64,
    refused: [u64; 3],
    /// Headers turned down, the first of each kind: dword 0, the elements,
    /// where they and the box nodes begin.
    headers: Vec<(u32, u32, u32, u32)>,
}

struct Rays {
    pass: Pass,
    tops: [Option<Top>; ROOTS],
    generations: u64,
    /// Per host view heap (by address): the structures its run of slots
    /// views, and the run's first slot.
    heaps: HashMap<usize, ([u64; ROOTS], u32)>,
    bottoms: Bottoms,
    /// Pages the mirrors asked for, and the frame each was last asked in.
    lacking: HashMap<u32, u64>,
    /// What each place's structure holds, as the lists were submitted.
    held: [Held; ROOTS],
    frame: u64,
    stats: Stats,
}

#[derive(Default)]
struct Stats {
    from: Option<(std::time::Instant, u64)>,
    /// Dispatches that asked, that asked nothing (too many structures, no
    /// room), mirrors recorded.
    asked: u64,
    refused: u64,
    mirrors: u64,
    /// Mirrors not made at a list's submission: the one before still held.
    kept: u64,
    /// Pages of title memory asked for because a mirror found no copy.
    lacked: u64,
    /// The counts as last read.
    counts: [u64; RAY_COUNTS as usize],
    said: u32,
}

// SAFETY: the mappings are of buffers the struct owns; all access is under
// the mutex. D3D12 objects are free-threaded.
unsafe impl Send for Rays {}

static RAYS: Mutex<Option<Option<Rays>>> = Mutex::new(None);

/// What a list has mirrored since its last dispatch that stores by address:
/// per place the generation mirrored (`u64::MAX`: its root is cleared, 0:
/// nothing known), and the generation the pass only looked through for a
/// program that does not ask (no structure of the host's was made then).
#[derive(Default, Clone, Copy)]
pub(crate) struct Mirrored([u64; ROOTS], [u64; ROOTS]);

/// What a walking dispatch binds.
#[derive(Clone, Copy, Default)]
pub(crate) struct Ready {
    /// The view heap slot of the first structure (`USER_RAY_VIEWS`); 0: the
    /// dispatch asks nothing.
    pub(crate) views: u32,
    pub(crate) roots: u64,
    pub(crate) counts: u64,
}

fn buffer(host: &crate::host::Host, bytes: u64, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a device-local buffer.
    let ok = unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) };
    if let Err(e) = ok {
        tracing::warn!(error = %e, bytes, "ray queries: no buffer");
    }
    made
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

fn turn(list: &ID3D12GraphicsCommandList, buffer: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: the same pointer, not counted; the barrier is used
                // while the buffer lives.
                pResource: unsafe { std::mem::transmute_copy(buffer) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    };
    // SAFETY: an open list and a live buffer.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// The sizes of a structure of the host's with these inputs: the structure,
/// the scratch memory.
fn sizes(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> Option<(u64, u64)> {
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: writes `info`; the inputs live through the call.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
    (info.ResultDataMaxSizeInBytes != 0).then_some((info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes.max(256)))
}

fn top_inputs(capacity: u32, instances: u64) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: top_flags(),
        NumDescs: capacity,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances },
    }
}

/// The triangles of `nodes` triangle nodes as the `triangles` pass writes
/// them at `vertices`: two to a node, three vertices each.
fn triangle_geometry(nodes: u32, vertices: u64) -> D3D12_RAYTRACING_GEOMETRY_DESC {
    D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: DXGI_FORMAT_UNKNOWN,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: 0,
                VertexCount: 6 * nodes,
                IndexBuffer: 0,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: vertices, StrideInBytes: 12 },
            },
        },
    }
}

fn bottom_inputs(geometry: &D3D12_RAYTRACING_GEOMETRY_DESC) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geometry },
    }
}

impl Pass {
    fn new(host: &'static crate::host::Host) -> Option<Pass> {
        let device: ID3D12Device5 = host.device.cast().ok()?;
        let mut root: Option<ID3D12RootSignature> = None;
        let mut pipeline = |entry| -> Option<ID3D12PipelineState> {
            let code = crate::host::compile(SOURCE, entry, s!("cs_5_1"))
                .inspect_err(|e| tracing::warn!(error = %e, "ray queries: a pass does not compile"))
                .ok()?;
            // SAFETY: the root signature is inside the shader; plain creations.
            unsafe {
                if root.is_none() {
                    root = Some(device.CreateRootSignature(0, &code).ok()?);
                }
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                device
                    .CreateComputePipelineState(&desc)
                    .inspect_err(|e| tracing::warn!(error = %e, "ray queries: no pipeline of a pass"))
                    .ok()
            }
        };
        let mirror = pipeline(s!("mirror"))?;
        let triangles = pipeline(s!("triangles"))?;
        let built = pipeline(s!("built"))?;
        // The unit cube: one box of a procedural primitive, 0 to 1.
        let (corners, data) = host.shared_buffer(256)?;
        // SAFETY: a fresh mapping of 256 bytes.
        unsafe { data.cast::<[f32; 6]>().write_unaligned([0.0, 0.0, 0.0, 1.0, 1.0, 1.0]) };
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                AABBs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                    AABBCount: 1,
                    // SAFETY: a live buffer.
                    AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: unsafe { corners.GetGPUVirtualAddress() }, StrideInBytes: 24 },
                },
            },
        };
        let inputs = bottom_inputs(&geometry);
        let Some((bytes, scratch_bytes)) = sizes(&device, &inputs) else {
            tracing::warn!("ray queries: the host builds no ray-tracing structures");
            return None;
        };
        let cube = buffer(host, bytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
        let scratch = buffer(host, scratch_bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        // Built now: any list may be the first to run.
        crate::host::upcheck::run(host, |list| {
            let Ok(list4) = list.cast::<ID3D12GraphicsCommandList4>() else { return };
            // SAFETY: an open list; live buffers of the sizes asked for.
            unsafe {
                list4.BuildRaytracingAccelerationStructure(
                    &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: cube.GetGPUVirtualAddress(),
                        Inputs: inputs,
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                    },
                    None,
                );
            }
            uav_barrier(list);
        })?;
        let roots = host.uav_buffer(256)?;
        let counts = host.uav_buffer(u64::from(4 * (RAY_COUNTS + RAY_RECORDS * RAY_RECORD_DWORDS)).next_multiple_of(256))?;
        let claims = host.uav_buffer(CLAIMS * 4)?;
        let (notes, data) = host.shared_buffer(NOTES as u64)?;
        let (table, entries) = host.shared_buffer((TABLE * ENTRY * 4) as u64)?;
        // SAFETY: fresh mappings of those sizes.
        unsafe {
            std::ptr::write_bytes(data, 0, NOTES);
            std::ptr::write_bytes(entries, 0, TABLE * ENTRY * 4);
        }
        crate::host::name(&cube, || "ray queries: the unit cube".into());
        crate::host::name(&roots, || "ray queries: the roots".into());
        crate::host::name(&counts, || "ray queries: the counts".into());
        crate::host::name(&notes, || "ray queries: the notes".into());
        crate::host::name(&table, || "ray queries: the bottom levels".into());
        tracing::info!(
            mode = mode(),
            unbounded = unbounded(),
            triangles = takes_triangles(),
            mb = budget_set().map_or(FLOOR_MB, |b| b >> 20),
            "ray queries: the host mirrors the title's top-level structures"
        );
        Some(Pass { root: root?, mirror, triangles, built, cube, roots, counts, notes: (notes, data.cast()), table: (table, entries.cast()), claims })
    }
}

impl Top {
    fn new(host: &crate::host::Host, address: u64, capacity: u32, generation: u64, frame: u64) -> Option<Top> {
        let device: ID3D12Device5 = host.device.cast().ok()?;
        let instances = host.uav_buffer(u64::from(capacity) * 64)?;
        // SAFETY: a live buffer.
        let (bytes, scratch) = sizes(&device, &top_inputs(capacity, unsafe { instances.GetGPUVirtualAddress() }))?;
        let structure = buffer(host, bytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
        let scratch = buffer(host, scratch, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        crate::host::name(&structure, || format!("ray queries: the mirror of {address:#x}"));
        tracing::info!(
            address = format_args!("{address:#x}"),
            capacity,
            kb = bytes >> 10,
            "ray queries: a top-level structure of the host's"
        );
        Some(Top { seen: frame, generation, target: Target { address, capacity, instances, structure, scratch } })
    }
}

/// The first place in the table of the bottom level with this key, as the
/// pass computes it.
fn table_place(key: u32) -> usize {
    (key.wrapping_mul(0x9E37_79B1) >> (32 - TABLE.trailing_zeros())) as usize
}

/// For how many frames without a mirror's finding it a structure is kept
/// when `short` bytes of structures were turned down for no memory:
/// [`UNWALKED`], or less (never under [`PRESSED`]) so that giving up
/// `structures` (frames unfound, bytes) from the longest unfound on frees as
/// many bytes.
fn pressed_limit(mut structures: Vec<(u64, u64)>, short: u64) -> u64 {
    if short == 0 {
        return UNWALKED;
    }
    structures.retain(|&(idle, _)| (PRESSED..UNWALKED).contains(&idle));
    structures.sort_unstable_by_key(|&(idle, _)| std::cmp::Reverse(idle));
    let (mut freed, mut limit) = (0, UNWALKED);
    for (idle, bytes) in structures {
        if freed >= short {
            break;
        }
        freed += bytes;
        limit = idle;
    }
    limit
}

impl Bottoms {
    /// The bottom levels the mirrors did not find in the table get an entry
    /// (without a structure, so that they are not told of again), and those
    /// the structure builder has left alone for [`QUIET`] frames a job
    /// (`build`: structures are made at all).
    fn look(&mut self, pass: &Pass, host: &crate::host::Host, frame: u64, build: bool) {
        let notes = pass.notes.1;
        // SAFETY: inside the notes' mapping. The card may be writing: a
        // record read torn gets an entry that never fits its header, which
        // the pass that takes the triangles finds out.
        let told = (unsafe { notes.add(WANTED_COUNT).read_volatile() } as usize).min(WANTED);
        for n in 0..told {
            // SAFETY: as above.
            let record: [u32; 17] = std::array::from_fn(|k| unsafe {
                notes.add(WANTED_AT + WANTED_DWORDS * n + if k == 0 { 0 } else { 3 + k }).read_volatile()
            });
            let key = record[0];
            let header: [u32; 16] = std::array::from_fn(|k| record[1 + k]);
            if key == 0 {
                continue;
            }
            if let Some(seen) = self.seen.get_mut(&key) {
                // Another header at the same place (built anew, or moved
                // with what it holds): the entry is that one's now, without
                // a structure. (What moves every frame would fill the table
                // with an entry a frame otherwise.)
                if seen.header == header || self.jobs.iter().any(|j| j.entry == seen.entry) {
                    continue;
                }
                // SAFETY: inside the table's mapping. The key away first and
                // back last: no mirror takes the entry half written.
                unsafe {
                    let at = pass.table.1.add(seen.entry as usize * ENTRY);
                    at.write_volatile(GONE);
                    for k in 1..4 {
                        at.add(k).write_volatile(0);
                    }
                    for (k, &word) in header.iter().enumerate() {
                        at.add(4 + k).write_volatile(word);
                    }
                    at.add(STAMP).write_volatile(self.tick as u32);
                    at.add(WHY).write_volatile(WHY_YOUNG);
                    at.write_volatile(key);
                }
                if let Some((arena, start, bytes)) = seen.place.take() {
                    self.arenas[arena].give(start, bytes);
                    self.bytes -= bytes;
                    self.gone_bytes += bytes;
                }
                *seen = Seen { header, first: frame, entry: seen.entry, decided: false, starved: false, wanted: false, place: None, taken: 0 };
                continue;
            }
            let Some(entry) = self.places.take(key) else {
                self.refused[1] += 1;
                if self.placeless.len() < 4096 {
                    self.placeless.insert(key);
                }
                continue;
            };
            self.placeless.remove(&key);
            // The key last: an entry is one the pass may take once it has it.
            // SAFETY: inside the table's mapping, an entry no pass matches yet.
            unsafe {
                let at = pass.table.1.add(entry * ENTRY);
                for k in 1..4 {
                    at.add(k).write_volatile(0);
                }
                for (k, &word) in header.iter().enumerate() {
                    at.add(4 + k).write_volatile(word);
                }
                at.add(STAMP).write_volatile(self.tick as u32);
                at.add(WHY).write_volatile(WHY_YOUNG);
                at.write_volatile(key);
            }
            self.seen.insert(key, Seen { header, first: frame, entry: entry as u32, decided: false, starved: false, wanted: false, place: None, taken: 0 });
        }
        if told != 0 {
            // SAFETY: as above; what the card tells meanwhile it tells again.
            unsafe { notes.add(WANTED_COUNT).write_volatile(0) };
        }
        if !self.jobs.is_empty() {
            return;
        }
        self.tick += 1;
        if self.tick.is_multiple_of(64) {
            self.forget(pass);
            // What the card has left, for how much the structures may take.
            self.spare = host.video_memory().map(|m| m[0].saturating_sub(m[1]));
        }
        if !build {
            return;
        }
        let budget = budget(budget_set(), self.spare, self.bytes);
        let Ok(device) = host.device.cast::<ID3D12Device5>() else {
            return;
        };
        let mut nodes_now = 0;
        for (&key, seen) in self.seen.iter_mut() {
            let header = seen.header;
            if seen.place.is_some() {
                // A taking that found memory missing on the card: once more,
                // some frames on.
                // SAFETY: inside the table's mapping; the card writes the
                // dword once per taking.
                let status = unsafe { pass.table.1.add(seen.entry as usize * ENTRY + 3) };
                // SAFETY: as above.
                if unsafe { status.read_volatile() } == 2 {
                    // SAFETY: as above.
                    unsafe {
                        status.write_volatile(0);
                        pass.table.1.add(seen.entry as usize * ENTRY + WHY).write_volatile(WHY_YOUNG);
                    }
                    if let Some((arena, start, bytes)) = seen.place.take() {
                        self.arenas[arena].give(start, bytes);
                        self.bytes -= bytes;
                    }
                    (seen.decided, seen.wanted, seen.first) = (false, false, frame.saturating_sub(QUIET - 4));
                    self.again += 1;
                    continue;
                }
                // The builder came to it again since (a shipped one's
                // triangle nodes are unpacked when its mesh has arrived,
                // which may be long after its boxes): what the host took is
                // not what is there. Looked at every 16th frame.
                if (u64::from(seen.entry) + frame).is_multiple_of(16) {
                    let address = u64::from(key) << 8;
                    let len = (u64::from(header[1]) + 1) * 64;
                    let last = crate::memory::packed_last(address).max(crate::memory::built_last(address, len));
                    if last.is_some_and(|last| last > seen.taken) {
                        // SAFETY: inside the table's mapping: no structure,
                        // so the mirrors take its box until the next.
                        unsafe {
                            let at = pass.table.1.add(seen.entry as usize * ENTRY);
                            for k in 1..4 {
                                at.add(k).write_volatile(0);
                            }
                            at.add(WHY).write_volatile(WHY_YOUNG);
                        }
                        if let Some((arena, start, bytes)) = seen.place.take() {
                            self.arenas[arena].give(start, bytes);
                            self.bytes -= bytes;
                        }
                        (seen.decided, seen.wanted, seen.first) = (false, false, frame);
                        self.stale += 1;
                    }
                }
                continue;
            }
            if seen.decided || seen.first + QUIET > frame {
                continue;
            }
            let address = u64::from(key) << 8;
            if crate::memory::packed_last(address).is_some_and(|last| last + QUIET > frame) {
                continue;
            }
            // What the builder may still be at: a shipped one it unpacks in
            // stages, any other it named or wrote to of late.
            let len = (u64::from(header[1]) + 1) * 64;
            if crate::memory::built_last(address, len).is_some_and(|last| last + QUIET > frame) {
                continue;
            }
            // Unpacked, of version 6, without the forms the triangles are
            // not plain in (packed, compressed, with planes around them).
            // A shipped one's triangle nodes lie before its box nodes; any
            // other's are as many as it has elements.
            let (from, boxes) = (header[13], header[10]);
            let shipped = header[0] == 0x8002_0006;
            let plain = header[0] & 0xFFF9_FFFF == 0x8000_0006;
            // (In the dumps every leaf a sound tree comes to lies within
            // the elements, of all three kinds of header.)
            let nodes = if shipped { boxes.saturating_sub(from) / 64 } else { header[3] };
            let sound = plain
                && from >= 64
                && from.is_multiple_of(64)
                && (!shipped || boxes.is_multiple_of(64))
                && (1..=NODES_MOST).contains(&nodes)
                && u64::from(from) + 64 * u64::from(nodes) <= len;
            if !sound && !self.headers.iter().any(|h| h.0 == header[0]) && self.headers.len() < 8 {
                self.headers.push((header[0], header[3], from, boxes));
            }
            // SAFETY: inside the table's mapping; a dword only the host writes.
            let why = unsafe { pass.table.1.add(seen.entry as usize * ENTRY + WHY) };
            if !sound {
                seen.decided = true;
                self.refused[0] += 1;
                // SAFETY: as above.
                unsafe { why.write_volatile(WHY_HEADER) };
                continue;
            }
            if nodes_now != 0 && nodes_now + nodes > NODES_A_FRAME {
                continue;
            }
            // Its memory on the card first: what no program came to of late
            // has no copy there.
            if !seen.wanted {
                seen.wanted = true;
                crate::memory::want(address, len);
                continue;
            }
            let geometry = triangle_geometry(nodes, 0x1000);
            let Some((bytes, scratch)) = sizes(&device, &bottom_inputs(&geometry)) else {
                seen.decided = true;
                continue;
            };
            let bytes = bytes.next_multiple_of(256);
            if self.bytes + bytes > budget {
                seen.decided = true;
                self.short += bytes;
                if !seen.starved {
                    seen.starved = true;
                    self.refused[2] += 1;
                }
                // SAFETY: as above.
                unsafe { why.write_volatile(WHY_MEMORY) };
                continue;
            }
            // Room in a piece, or another piece.
            let mut found = self.arenas.iter_mut().enumerate().find_map(|(n, a)| a.take(bytes).map(|at| (n, at)));
            if found.is_none() {
                let width = bytes.max(ARENA);
                let Some(piece) = buffer(host, width, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE) else {
                    seen.decided = true;
                    self.short += bytes;
                    if !seen.starved {
                        seen.starved = true;
                        self.refused[2] += 1;
                    }
                    // SAFETY: as above.
                    unsafe { why.write_volatile(WHY_MEMORY) };
                    continue;
                };
                crate::host::name(&piece, || "ray queries: structures of bottom levels".into());
                self.arenas.push(Arena { buffer: piece, free: vec![(0, width)] });
                let n = self.arenas.len() - 1;
                found = self.arenas[n].take(bytes).map(|at| (n, at));
            }
            let Some((arena, at)) = found else { continue };
            // SAFETY: a live buffer.
            let to = unsafe { self.arenas[arena].buffer.GetGPUVirtualAddress() } + at;
            self.bytes += bytes;
            seen.decided = true;
            seen.starved = false;
            // SAFETY: as above.
            unsafe { why.write_volatile(WHY_YOUNG) };
            seen.place = Some((arena, at, bytes));
            seen.taken = frame;
            nodes_now += nodes;
            self.built += 1;
            self.nodes += u64::from(nodes);
            self.takings = self.takings.wrapping_add(1).max(1);
            self.jobs.push(Job { address, from, nodes, entry: seen.entry, number: self.takings, arena, to, scratch });
        }
        // Where the triangles go, and the builds' scratch memory.
        let vertices = self.jobs.iter().map(|j| u64::from(j.nodes) * 72).sum::<u64>();
        let scratch = self.jobs.iter().map(|j| j.scratch).max().unwrap_or(0);
        for (held, bytes) in [(&mut self.vertices, vertices), (&mut self.scratch, scratch)] {
            if bytes > held.as_ref().map_or(0, |h| h.1) {
                let bytes = bytes.next_multiple_of(1 << 20);
                *held = buffer(host, bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).map(|b| (b, bytes));
            }
        }
        if self.vertices.is_none() || self.scratch.is_none() {
            // (Their entries stay without a structure.)
            self.jobs.clear();
        }
    }

    /// Forgets the bottom levels no mirror has found for [`UNWALKED`] frames
    /// (streamed out, built anew elsewhere, or under another header): the
    /// entry gives its place in the table up, the structure its memory. What
    /// was turned down for no memory is looked at again then.
    ///
    /// Where structures were turned down for no memory since the last time,
    /// those no mirror found for [`PRESSED`] frames go too, the longest
    /// unwalked first, until as many bytes are free as were turned down.
    ///
    /// A list recorded earlier and run later reads the table when it runs:
    /// it finds the entry gone, or what took its place, and that one's
    /// structure is built by a list sent before it.
    fn forget(&mut self, pass: &Pass) {
        let tick = self.tick;
        let idle_of = |seen: &Seen| {
            // SAFETY: inside the table's mapping; the card may be writing the
            // frame, and one read torn is another frame's.
            let stamp = u64::from(unsafe { pass.table.1.add(seen.entry as usize * ENTRY + STAMP).read_volatile() });
            (tick & 0xFFFF_FFFF).wrapping_sub(stamp) & 0xFFFF_FFFF
        };
        let short = std::mem::take(&mut self.short);
        let structures: Vec<(u64, u64)> =
            if short == 0 { Vec::new() } else { self.seen.values().filter_map(|seen| Some((idle_of(seen), seen.place?.2))).collect() };
        let limit = pressed_limit(structures, short);
        let mut freed = false;
        let (arenas, places) = (&mut self.arenas, &mut self.places);
        let (mut gone, mut gone_bytes, mut pressed) = (0, 0, 0);
        self.seen.retain(|_, seen| {
            let idle = idle_of(seen);
            // (One without a structure is told of again for nothing: what
            // is built anew at another place every frame must not fill the
            // table.)
            if idle < if seen.place.is_some() { limit } else { 128 } {
                return true;
            }
            // SAFETY: inside the table's mapping. The key first: no mirror
            // takes the entry then.
            unsafe {
                let at = pass.table.1.add(seen.entry as usize * ENTRY);
                at.write_volatile(GONE);
                for k in 1..4 {
                    at.add(k).write_volatile(0);
                }
            }
            for entry in places.give(seen.entry as usize) {
                // SAFETY: as above; an entry no look goes past (`Places`).
                unsafe { pass.table.1.add(entry * ENTRY).write_volatile(0) };
            }
            if let Some((arena, start, bytes)) = seen.place {
                arenas[arena].give(start, bytes);
                gone_bytes += bytes;
                freed = true;
                if idle < UNWALKED {
                    pressed += 1;
                }
            }
            gone += 1;
            false
        });
        self.bytes -= gone_bytes;
        self.gone += gone;
        self.gone_bytes += gone_bytes;
        self.pressed += pressed;
        if freed {
            for seen in self.seen.values_mut().filter(|s| s.starved) {
                seen.decided = false;
            }
        }
    }

    /// Records the jobs: per bottom level its triangles taken, the host's
    /// structure of them built, and the structure entered into the table.
    /// The buffers the list is to keep.
    fn record(&mut self, l: &ID3D12GraphicsCommandList, pass: &Pass, directory: u64, table: D3D12_GPU_DESCRIPTOR_HANDLE) -> Vec<ID3D12Resource> {
        let jobs = std::mem::take(&mut self.jobs);
        let (Some((vertices, _)), Some((scratch, _))) = (&self.vertices, &self.scratch) else {
            return Vec::new();
        };
        let Ok(list4) = l.cast::<ID3D12GraphicsCommandList4>() else {
            return Vec::new();
        };
        let mut kept = vec![vertices.clone(), scratch.clone()];
        // SAFETY: an open list with the heap of the copies' views set; live
        // buffers the list keeps.
        unsafe {
            uav_barrier(l);
            pass.bind(l, directory, table);
            let at = vertices.GetGPUVirtualAddress();
            l.SetComputeRootUnorderedAccessView(3, at);
            let mut vertex_at = 0u32;
            for job in &jobs {
                kept.push(self.arenas[job.arena].buffer.clone());
                let words = [
                    job.address as u32,
                    (job.address >> 32) as u32,
                    job.nodes,
                    job.from,
                    job.to as u32,
                    (job.to >> 32) as u32,
                    0,
                    job.number,
                    job.entry,
                    vertex_at,
                    0,
                    0,
                ];
                l.SetComputeRoot32BitConstants(0, 12, words.as_ptr().cast(), 0);
                l.SetPipelineState(&pass.triangles);
                l.Dispatch(job.nodes.div_ceil(64).max(1), 1, 1);
                uav_barrier(l);
                turn(l, vertices, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                let geometry = triangle_geometry(job.nodes, at + u64::from(vertex_at));
                list4.BuildRaytracingAccelerationStructure(
                    &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: job.to,
                        Inputs: bottom_inputs(&geometry),
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                    },
                    None,
                );
                turn(l, vertices, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                uav_barrier(l);
                l.SetPipelineState(&pass.built);
                l.Dispatch(1, 1, 1);
                vertex_at += job.nodes * 72;
            }
            uav_barrier(l);
        }
        kept
    }
}

impl Pass {
    /// The passes' root signature and what all of them read and write.
    ///
    /// # Safety
    /// An open list with the heap of `table` set.
    unsafe fn bind(&self, l: &ID3D12GraphicsCommandList, directory: u64, table: D3D12_GPU_DESCRIPTOR_HANDLE) {
        // SAFETY: the caller's; live buffers.
        unsafe {
            l.SetComputeRootSignature(&self.root);
            l.SetComputeRootShaderResourceView(1, directory);
            l.SetComputeRootDescriptorTable(2, table);
            l.SetComputeRootUnorderedAccessView(4, self.roots.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(5, self.notes.0.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(6, self.counts.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(7, self.table.0.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(8, self.claims.GetGPUVirtualAddress());
        }
    }
}

impl Rays {
    fn note(&self, at: usize) -> u32 {
        // SAFETY: inside the notes' mapping; the card may be writing, and a
        // value read torn is only a number in a log line or a size asked
        // for again.
        unsafe { self.pass.notes.1.add(at).read_volatile() }
    }

    /// Once a frame: mirrors that had no room get more; bottom levels told
    /// of are looked at; every ten seconds a line of what was counted.
    fn look(&mut self, frame: u64) {
        self.frame = frame;
        let Some(host) = host() else { return };
        for slot in 0..ROOTS {
            let (there, capacity) = (self.note(slot * NOTE + 1), self.note(slot * NOTE + 3));
            let Some(top) = &mut self.tops[slot] else { continue };
            // (What the pass noted of the capacity it ran with: a note of
            // an older generation asks for nothing.)
            if capacity != top.capacity || there <= top.capacity {
                continue;
            }
            let wanted = (there + there / 4 + 64).next_power_of_two().min(MOST);
            if wanted <= top.capacity {
                continue;
            }
            self.generations += 1;
            if let Some(new) = Top::new(host, top.address, wanted, self.generations, top.seen) {
                *top = new;
            }
        }
        if mode() != 0 {
            self.bottoms.look(&self.pass, host, frame, takes_triangles());
            self.bring_lacking(frame);
        }
        let now = std::time::Instant::now();
        let (since, from) = *self.stats.from.get_or_insert((now, frame));
        if now.duration_since(since).as_secs_f64() < 10.0 {
            return;
        }
        let frames = frame.wrapping_sub(from).max(1) as f64;
        let counts: [u64; RAY_COUNTS as usize] =
            std::array::from_fn(|n| u64::from(self.note(64 + 2 * n)) | u64::from(self.note(65 + 2 * n)) << 32);
        let d: [f64; RAY_COUNTS as usize] = std::array::from_fn(|n| counts[n].wrapping_sub(self.stats.counts[n]) as f64 / frames);
        let mut tops = String::new();
        for slot in 0..ROOTS {
            let Some(top) = &self.tops[slot] else { continue };
            let n = |k: usize| self.note(slot * NOTE + k);
            let passes = f64::from(n(4).max(1));
            let per = |k: usize| f64::from(n(k)) / passes;
            tops += &format!(
                "; {:#x}: header {:#x} root {:#x}, {} instances (room for {}), per mirror {:.0} boxes, {:.0} of triangles and {:.0} more of the same, \
                 {:.1} that hold nothing, {:.1} with a box upside down, {:.1} of those and without bounds not of triangles ({:.1} of them given the box of their first node), {:.1} switched off by us, \
                 {:.1} switched off, {:.1} their parent does not name, \
                 {:.2} without room",
                top.address,
                n(0),
                n(2),
                n(1),
                top.capacity,
                per(5),
                per(11),
                per(12),
                per(13),
                per(15),
                per(6),
                per(9),
                per(10),
                per(7),
                per(14),
                per(8),
            );
            let why = |k: usize| f64::from(self.note(WHYS_AT + slot * WHYS + k)) / passes;
            tops += &format!(
"; left out: {:.1} whose first node has no copy on the card, {:.1} whose first node is a triangle node without a triangle; \
                 a box around everything: {:.1} with a child's box without bounds in their first node, {:.1} whose first node is neither a box nor a triangle node, \
                 {:.1} whose matrix does not turn back; of them {:.1} their parent does not name, {:.1} with a box upside down, {:.1} with a box without bounds",
                why(0),
                why(1),
                why(2),
                why(3),
                why(4),
                why(5),
                why(6),
                why(7),
            );
            for k in (4..16).map(|k| slot * NOTE + k).chain((0..WHYS).map(|k| WHYS_AT + slot * WHYS + k)) {
                // SAFETY: inside the notes' mapping; a count the card adds
                // to meanwhile is lost to the next line.
                unsafe { self.pass.notes.1.add(k).write_volatile(0) };
            }
        }
        let b = &self.bottoms;
        // What a check did not find (`VICTORY_HW_RT_VERIFY`): the newest
        // records, as the programs wrote them.
        let mut lacking = String::new();
        if d[5] > 0.0 {
            for r in 0..(RAY_RECORDS as usize).min(8) {
                let w: [u32; RAY_RECORD_DWORDS as usize] = std::array::from_fn(|k| self.note(RECORDS_AT + r * RAY_RECORD_DWORDS as usize + k));
                if w[1] == 0 {
                    continue;
                }
                lacking += &format!(
                    "; lacking: instance node {:#x}, triangle node {:#x} kind {} (found {:#x}), at {} of {}, from ({}, {}, {})",
                    u64::from(w[0]) << 6,
                    u64::from(w[1]) << 6,
                    w[2] & 7,
                    w[2] >> 8,
                    f32::from_bits(w[3]),
                    f32::from_bits(w[4]),
                    f32::from_bits(w[5]),
                    f32::from_bits(w[6]),
                    f32::from_bits(w[7]),
                );
            }
        }
        let leaf: [u32; LEAF_DWORDS] = std::array::from_fn(|k| self.note(LEAF_AT + k));
        if leaf[20] != 0 {
            tracing::info!(
                "ray queries: {:.1} instances a frame whose walk begins at triangle 2 or 3 of a node; one: bottom level {:#x}, pointer {:#x}, instance {}, {} of its four vertices are numbers, the node {:x?}",
                f64::from(leaf[20]) / frames,
                u64::from(leaf[0]) << 8,
                leaf[1],
                leaf[2],
                leaf[3],
                &leaf[4..20]
            );
            // SAFETY: inside the notes' mapping; a count the card adds to
            // meanwhile is lost to the next line.
            unsafe { self.pass.notes.1.add(LEAF_AT + 20).write_volatile(0) };
        }
        if d[5] > 0.0 {
            for n in 0..DUMPS {
                let w: [u32; DUMP_DWORDS] = std::array::from_fn(|k| self.note(DUMP_AT + n * DUMP_DWORDS + k));
                if w[1] == 0 {
                    continue;
                }
                let (instance, node, bottom) = (u64::from(w[0]) << 6, u64::from(w[1]) << 6, u64::from(w[71]) << 8);
                // The CPU's bytes of the same, where title memory has them.
                let cpu = |at: u64, dwords: usize| {
                    let mut bytes = vec![0u8; dwords * 4];
                    let read = crate::texture::committed(at as *const u8, bytes.len()) && crate::host::read_into(at as *const u8, &mut bytes);
                    read.then(|| bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect::<Vec<u32>>())
                };
                tracing::info!(
                    "ray queries: lacking dump {n}: instance node {instance:#x} (directory {:#x}), triangle node {node:#x} kind {} found {:#x} (directory {:#x}, in a title buffer {:?}, unified {}), \
                     bottom level {bottom:#x} (directory {:#x}, in a title buffer {:?}); the instance's link {:x?} matrix {:x?} rest {:x?}; the triangle node on the card {:x?}, the CPU's {:x?}; \
                     the header on the card {:x?}, the CPU's {:x?}",
                    w[68],
                    w[2] & 7,
                    w[2] >> 8,
                    w[69],
                    crate::shadow::in_buffer(node, 64),
                    crate::um::covers(node, 64),
                    w[70],
                    crate::shadow::in_buffer(bottom, 64),
                    &w[4 + 12..4 + 16],
                    &w[4 + 16..4 + 28],
                    &w[4 + 28..4 + 32],
                    &w[36..52],
                    cpu(node, 16),
                    &w[52..68],
                    cpu(bottom, 16),
                );
            }
        }
        tracing::info!(
            "ray queries: per frame {:.1} dispatches that ask ({:.1} more ask nothing), {:.1} mirrors made ({:.1} more still held), {:.2} pages asked for; {:.0} walks begun, {:.0} candidates of triangles \
             and {:.0} of boxes, {:.0} ways up by the parents, {:.0} walks ended; checked: {:.0} triangles hit, {:.0} of them found as triangles, {:.0} of them LACKING \
             ({:.0} more in walks that began unseen); \
             box candidates by why: {:.0} no structure yet, {:.0} header, {:.0} no memory, {:.0} other, {:.0} box of the first node, {:.0} box around everything; \
             bottom levels: {} known, {} structures of {} triangle nodes made ({} again for memory the card had no copy of, {} given up because the builder came again), {} MB in use \
             (of {} MB at most, the card has {} MB to spare), {} forgotten \
             ({} MB given up, {} of them early for want of memory), turned down {} for their header, \
             {} without a place in the table now ({} tellings), {} for no memory{}{}",
            self.stats.asked as f64 / frames,
            self.stats.refused as f64 / frames,
            self.stats.mirrors as f64 / frames,
            self.stats.kept as f64 / frames,
            self.stats.lacked as f64 / frames,
            d[0],
            d[1],
            d[2],
            d[3],
            d[7],
            d[4],
            d[8],
            d[5],
            d[9],
            d[10],
            d[11],
            d[12],
            d[13],
            d[14],
            d[15],
            b.seen.len(),
            b.built,
            b.nodes,
            b.again,
            b.stale,
            b.bytes >> 20,
            budget(budget_set(), b.spare, b.bytes) >> 20,
            b.spare.map_or(-1, |s| (s >> 20) as i64),
            b.gone,
            b.gone_bytes >> 20,
            b.pressed,
            b.refused[0],
            b.placeless.len(),
            b.refused[1],
            b.refused[2],
            tops,
            lacking
        );
        // Some of the instances that are a box around everything.
        let mut some = String::new();
        for r in 0..16 {
            let w: [u32; 4] = std::array::from_fn(|k| self.note(SOME_AT + 4 * r + k));
            if w[3] == 0 {
                continue;
            }
            let known = b.seen.get(&w[0]);
            some += &format!(
                " [{:#x} begins {:#x} header {} top {}: {}]",
                u64::from(w[0]) << 8,
                w[1],
                if w[2] != 0 { "there" } else { "not there" },
                w[3] - 1,
                known.map_or("not told of".to_string(), |k| format!(
                    "header {:#x} nodes {} elements {} decided {} starved {} structure {}",
                    k.header[0],
                    k.header[1],
                    k.header[3],
                    k.decided,
                    k.starved,
                    k.place.is_some()
                )),
            );
            for k in 0..4 {
                // SAFETY: inside the notes' mapping.
                unsafe { self.pass.notes.1.add(SOME_AT + 4 * r + k).write_volatile(0) };
            }
        }
        if !some.is_empty() {
            tracing::info!("ray queries: some instances that are a box around everything:{some}");
        }
        if !b.headers.is_empty() {
            tracing::info!(headers = ?format_args!("{:x?}", b.headers), "ray queries: headers of bottom levels turned down (dword 0, elements, where they begin, where the box nodes begin)");
        }
        self.stats = Stats { from: Some((now, frame)), counts, said: self.stats.said, ..Default::default() };
    }

    /// The pages the mirrors found no copy of where an instance's walk
    /// begins are asked for ([`crate::memory::want`], which takes only what
    /// is the title's): a walk reads zeros there until then, and the mirror
    /// leaves the instance out. Each at most every 64 frames: an instance
    /// record that is not sound names memory that never comes.
    fn bring_lacking(&mut self, frame: u64) {
        for n in 0..LACKS {
            let page = self.note(LACK_AT + n);
            if page == 0 {
                continue;
            }
            // SAFETY: inside the notes' mapping; what the card writes
            // meanwhile it writes again with the next mirror.
            unsafe { self.pass.notes.1.add(LACK_AT + n).write_volatile(0) };
            let asked = self.lacking.entry(page).or_insert(u64::MAX);
            if *asked != u64::MAX && asked.wrapping_add(64) > frame {
                continue;
            }
            *asked = frame;
            self.stats.lacked += 1;
            crate::memory::want(u64::from(page) << 16, 1);
        }
        if self.lacking.len() > 4096 {
            self.lacking.retain(|_, asked| asked.wrapping_add(64) > frame);
        }
    }

    /// The place of the structure at `address`, taking one if it has none.
    fn place(&mut self, address: u64) -> Option<usize> {
        let frame = self.frame;
        if let Some(slot) = self.tops.iter().position(|t| t.as_ref().is_some_and(|t| t.address == address)) {
            if let Some(top) = &mut self.tops[slot] {
                top.seen = frame;
            }
            return Some(slot);
        }
        let slot = self
            .tops
            .iter()
            .position(Option::is_none)
            .or_else(|| self.tops.iter().position(|t| t.as_ref().is_some_and(|t| t.seen + IDLE < frame)))?;
        self.generations += 1;
        let capacity = self.tops[slot].as_ref().map_or(FIRST, |t| t.capacity);
        match &mut self.tops[slot] {
            // The buffers stay: every list makes what it uses of them.
            Some(top) => (top.target.address, top.seen, top.generation) = (address, frame, self.generations),
            none => *none = Some(Top::new(host()?, address, capacity, self.generations, frame)?),
        }
        Some(slot)
    }

    /// The run of slots of `heap` with the structures as they are now.
    fn views(&mut self, heap: &HostHeap) -> Option<u32> {
        // (A place given to another structure keeps its buffers.)
        let buffers: [u64; ROOTS] = std::array::from_fn(|k| {
            // SAFETY: a live buffer.
            self.tops[k].as_ref().map_or(0, |t| unsafe { t.structure.GetGPUVirtualAddress() })
        });
        let key = std::ptr::from_ref(heap) as usize;
        if let Some(&(made, base)) = self.heaps.get(&key)
            && made == buffers
        {
            return Some(base);
        }
        // A new run: a list recorded and not yet run reads the old one,
        // whose structures it made itself.
        // shortcut: the old run's slots are not given back.
        let base = heap.dynamic(RAY_ROOTS)?;
        for (k, top) in self.tops.iter().enumerate() {
            heap.structure_at(base + k as u32, top.as_ref().map(|t| &t.structure));
        }
        self.heaps.insert(key, (buffers, base));
        Some(base)
    }
}

/// Records the mirrors of `work` (a place, and the structure there or none
/// to clear the place's root) into `list`, which has the heap set that
/// `table` is in: the run of the views of title memory's copies, which
/// `directory` leads to. `epoch`: the number of the first of them (the
/// others count on from it). False if the list builds no structures.
fn record(
    l: &ID3D12GraphicsCommandList,
    pass: &Pass,
    directory: u64,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    work: &[(usize, Option<&Target>)],
    flags: u32,
    (epoch, frame): (u32, u32),
) -> bool {
    let Ok(list4) = l.cast::<ID3D12GraphicsCommandList4>() else {
        return false;
    };
    // SAFETY: an open list with the heap of the copies' views set; live
    // buffers the caller keeps for the list.
    unsafe {
        uav_barrier(l);
        pass.bind(l, directory, table);
        l.SetPipelineState(&pass.mirror);
        let cube = pass.cube.GetGPUVirtualAddress();
        for (n, &(slot, top)) in work.iter().enumerate() {
            let (address, capacity, instances) = match top {
                Some(top) => (top.address, top.capacity, &top.instances),
                // (Any buffer: nothing is written to it.)
                None => (0, 0, &pass.counts),
            };
            let words = [
                address as u32,
                (address >> 32) as u32,
                capacity,
                slot as u32,
                cube as u32,
                (cube >> 32) as u32,
                flags,
                epoch_after(epoch, n as u32),
                0,
                0,
                frame,
                0,
            ];
            l.SetComputeRoot32BitConstants(0, 12, words.as_ptr().cast(), 0);
            l.SetComputeRootUnorderedAccessView(3, instances.GetGPUVirtualAddress());
            l.Dispatch(capacity.div_ceil(64).max(1), 1, 1);
            // (The next reads the claims this one wrote as an earlier mirror's.)
            uav_barrier(l);
        }
        for &(_, top) in work {
            let Some(top) = top else { continue };
            if flags & 4 != 0 {
                continue;
            }
            turn(l, &top.instances, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            list4.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: top.structure.GetGPUVirtualAddress(),
                    Inputs: top_inputs(top.capacity, top.instances.GetGPUVirtualAddress()),
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: top.scratch.GetGPUVirtualAddress(),
                },
                None,
            );
            turn(l, &top.instances, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        }
        uav_barrier(l);
    }
    true
}

/// The number of the mirror `n` after the one numbered `epoch`: 1 to 32767.
fn epoch_after(epoch: u32, n: u32) -> u32 {
    (epoch + n) % 32767 + 1
}

/// Before a dispatch of a program that walks, in `list` with `heap` set:
/// the structures at `candidates` (the views whose addresses the program
/// takes) are mirrored if this list has not since its last dispatch that
/// stores by address (`mirrored` says), and the roots of the others are
/// cleared. `asks`: the program asks the host's structures (else the pass
/// only switches instances off, `VICTORY_RAY_UNBOUNDED=off`). `memory`: what
/// the list reads title memory by.
///
/// What the dispatch binds, and whether anything was recorded (the list's
/// compute root signature and pipeline are then ours).
pub(crate) fn before(
    list: &HostList,
    heap: &HostHeap,
    memory: &crate::memory::Ready,
    candidates: &[u64],
    asks: bool,
    mirrored: &mut Mirrored,
    at: &mut AtSubmission,
) -> (Ready, bool) {
    let mut guard = RAYS.lock().unwrap_or_else(|e| e.into_inner());
    let rays = guard.get_or_insert_with(|| {
        let host = host()?;
        Some(Rays {
            pass: Pass::new(host)?,
            tops: Default::default(),
            generations: 0,
            heaps: HashMap::new(),
            bottoms: Bottoms::default(),
            lacking: HashMap::new(),
            held: [Held::Unknown; ROOTS],
            frame: u64::MAX,
            stats: Stats::default(),
        })
    });
    let Some(rays) = rays else {
        return (Ready::default(), false);
    };
    let frame = crate::frame::current();
    if rays.frame != frame {
        rays.look(frame);
    }
    // SAFETY: live buffers.
    let (roots, counts) = unsafe { (rays.pass.roots.GetGPUVirtualAddress(), rays.pass.counts.GetGPUVirtualAddress()) };
    let mut ready = Ready { views: 0, roots, counts };
    let mut distinct: Vec<u64> = Vec::new();
    for &at in candidates {
        if at != 0 && !distinct.contains(&at) {
            distinct.push(at);
        }
    }
    // The places of its structures; with one too many it asks nothing.
    let mut places = [false; ROOTS];
    let mut all = distinct.len() <= ROOTS;
    if all {
        for &at in &distinct {
            match rays.place(at) {
                Some(slot) => places[slot] = true,
                None => all = false,
            }
        }
    }
    // (A program that does not ask needs no views: the pass only switches
    // instances off for it.)
    let views = match (all, asks) {
        (true, true) => rays.views(heap),
        (true, false) => Some(0),
        _ => None,
    };
    if rays.stats.said < 12 {
        rays.stats.said += 1;
        tracing::info!(frame, asks, candidates = ?format_args!("{distinct:x?}"), ?places, ?views, "ray queries: a dispatch that walks");
    }
    let Some(views) = views else {
        rays.stats.refused += 1;
        return (ready, false);
    };
    rays.stats.asked += 1;
    ready.views = views;
    const KEPT: usize = usize::MAX - (13 << 33);
    if list.first_use(KEPT) {
        list.keep(&rays.pass.root);
        list.keep(&rays.pass.mirror);
        list.keep(&rays.pass.triangles);
        list.keep(&rays.pass.built);
        list.keep(&rays.pass.cube);
        list.keep(&rays.pass.roots);
        list.keep(&rays.pass.counts);
        list.keep(&rays.pass.notes.0);
        list.keep(&rays.pass.table.0);
        list.keep(&rays.pass.claims);
    }
    let table = heap.gpu_handle(memory.base);
    // The bottom levels whose triangles are due: this list takes them.
    let jobs = asks && !rays.bottoms.jobs.is_empty();
    if jobs {
        at.spoils = true;
        for buffer in rays.bottoms.record(&list.list, &rays.pass, memory.directory, table) {
            list.keep(&buffer);
        }
    }
    // What is to do: a mirror of each of its structures that this list has
    // not made, and no root of a structure it has not made.
    let mut work: Vec<(usize, Option<&Target>)> = Vec::new();
    let mut generations = [0; ROOTS];
    for slot in 0..ROOTS {
        match &rays.tops[slot] {
            Some(top) if places[slot] => {
                let made = mirrored.0[slot] == top.generation;
                generations[slot] = top.generation;
                if asks && !made {
                    mirrored.0[slot] = top.generation;
                    work.push((slot, Some(&top.target)));
                } else if !asks && !made && mirrored.1[slot] != top.generation {
                    mirrored.1[slot] = top.generation;
                    work.push((slot, Some(&top.target)));
                }
            }
            _ => {
                // (Only a program that asks reads the roots.)
                if asks && mirrored.0[slot] != u64::MAX {
                    mirrored.0[slot] = u64::MAX;
                    work.push((slot, None));
                }
            }
        }
    }
    if work.is_empty() {
        return (ready, jobs);
    }
    for &(_, top) in &work {
        if let Some(top) = top {
            list.keep(&top.instances);
            list.keep(&top.structure);
            list.keep(&top.scratch);
        }
    }
    let flags = unbounded()
        | if asks { 0 } else { 4 }
        | if asks && takes_triangles() { 8 } else { 0 }
        | if victory_shader::bvh::upside_down_misses() { 16 } else { 0 }
        | if drops_flat() { 32 } else { 0 };
    let epoch = rays.bottoms.epoch;
    rays.bottoms.epoch = epoch_after(epoch, work.len() as u32);
    // Ahead of the list's first walk, with nothing of its own before it
    // that a mirror depends on: left to the list's submission.
    // (As long as nothing in the list stores: a mirror ahead of the list is
    // then the mirror at any place in it. One asked for later takes the
    // place of a root cleared for an earlier dispatch, which did not walk
    // that structure either way.)
    if asks && !jobs && !at.spoils && !mirrors_all() && at.first.as_ref().is_none_or(|f| f.heap == heap.heap && f.flags == flags) {
        let first = at.first.get_or_insert_with(|| First {
            work: Vec::new(),
            directory: memory.directory,
            table,
            heap: heap.heap.clone(),
            flags,
            tick: rays.bottoms.tick as u32,
            frame,
        });
        for (n, &(slot, target)) in work.iter().enumerate() {
            // (The number `record` gives the mirror `n` after `epoch`.)
            let item = (slot, target.map(|t| (t.clone(), generations[slot])), epoch + n as u32);
            match first.work.iter_mut().find(|w| w.0 == slot) {
                // (A root to clear for a dispatch that does not walk the
                // structure, after one of the list that does: the mirror
                // stays, for the one that does.)
                Some(was) if was.1.is_some() && item.1.is_none() => {}
                Some(was) => *was = item,
                None => first.work.push(item),
            }
        }
        return (ready, jobs);
    }
    // A mirror in the list's middle: what holds after the list is not known
    // at its submission's start.
    at.spoils = true;
    rays.stats.mirrors += work.iter().filter(|w| w.1.is_some()).count() as u64;
    if !record(&list.list, &rays.pass, memory.directory, table, &work, flags, (epoch, rays.bottoms.tick as u32)) {
        return (Ready { views: 0, ..ready }, jobs);
    }
    (ready, true)
}

/// The view of the structure at `location` (0: one that holds nothing), for
/// [`HostHeap::structure_at`].
pub(crate) fn view(location: u64) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV { Location: location },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pass and the host agree on where the notes' parts lie.
    #[test]
    fn the_pass_has_the_notes_where_the_host_reads_them() {
        for (name, dwords) in [("RECORDS_AT", RECORDS_AT), ("SOME_AT", SOME_AT), ("LACK_AT", LACK_AT), ("DUMP_AT", DUMP_AT), ("LEAF_AT", LEAF_AT)] {
            let line = format!("#define {name} {}\n", 4 * dwords);
            assert!(SOURCE.contains(&line), "{line}");
        }
        assert_eq!(DUMP_DWORDS * 4, 288, "the pass writes 288 bytes a dump");
        const { assert!(NOTES >= 4 * (LEAF_AT + LEAF_DWORDS)) };
    }

    /// The pass compiles with the system's compiler.
    /// The pass looks where the host puts: the same table, the same places.
    #[test]
    fn the_pass_and_the_host_agree_on_the_table() {
        assert!(TABLE.is_power_of_two());
        for define in [
            format!("#define TABLE {TABLE}\n"),
            format!("#define TABLE_SHIFT {}\n", 32 - TABLE.trailing_zeros()),
            format!("#define PROBES {PROBES}\n"),
        ] {
            assert!(SOURCE.contains(&define), "{define}");
        }
        assert_eq!(WHY * 4, 88, "the pass reads why at byte 88 of an entry");
        assert!(SOURCE.contains("table.Load(e + 88)"));
        // (The walks count their box candidates by why from count 10 on, six
        // of them: `victory_shader::emit`, `walk.rs`, `BOX_WHYS_AT`.)
        assert_eq!(RAY_COUNTS, 16);
    }

    /// What a look of the pass finds: the entry of `key`, as it goes along
    /// the places (`keys`: what the card reads, 0 never held one).
    fn found(keys: &[u32], key: u32) -> Option<usize> {
        let first = table_place(key);
        for probe in 0..PROBES {
            let e = (first + probe) % TABLE;
            if keys[e] == 0 {
                return None;
            }
            if keys[e] == key {
                return Some(e);
            }
        }
        None
    }

    /// A drive through the city: bottom levels come and go by the
    /// thousand, some 3,800 known at a time (run live-city-hwrt-thin1, where
    /// 8,192 entries with eight places each left bottom levels without one
    /// from 2,100 known on). None is turned down, every one known is found by
    /// the pass's look, and looks do not grow longer with what came and went.
    #[test]
    fn bottom_levels_that_come_and_go_all_find_a_place() {
        let mut places = Places::default();
        let mut keys = vec![0u32; TABLE];
        let mut known: Vec<(u32, usize)> = Vec::new();
        // (A generator of its own: the same churn every run.)
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let (mut turned_down, mut cycles, mut old_refused) = (0, 0, 0);
        // Addresses as the title has them: 64 KiB apart in one stretch, 256
        // bytes apart in another (structures built side by side at run time),
        // anywhere in a third.
        let key_of = |n: u64, r: u64| -> u32 {
            match n % 3 {
                0 => (0x0400_0000 + (r % 60_000) * 256) as u32,
                1 => (0x0900_0000 + r % 200_000) as u32,
                _ => (1 + r % 0x3FFF_FFFE) as u32,
            }
        };
        for round in 0..40_000u64 {
            // Up to 3,800 known, then one out for every one in; now and then
            // a district goes at once.
            let leave = if round % 5_000 == 4_999 { 1_500 } else { usize::from(known.len() >= 3_800) };
            for _ in 0..leave.min(known.len()) {
                let n = (next() % known.len() as u64) as usize;
                let (key, entry) = known.swap_remove(n);
                assert_eq!(keys[entry], key);
                keys[entry] = GONE;
                for e in places.give(entry) {
                    assert!(keys[e] == GONE, "only an entry given up is made empty");
                    keys[e] = 0;
                }
                cycles += 1;
            }
            let key = key_of(round, next());
            if known.iter().any(|&(k, _)| k == key) {
                continue;
            }
            match places.take(key) {
                Some(entry) => {
                    assert!(keys[entry] == 0 || keys[entry] == GONE);
                    keys[entry] = key;
                    known.push((key, entry));
                }
                None => turned_down += 1,
            }
            if round % 997 == 0 {
                for &(key, entry) in &known {
                    assert_eq!(found(&keys, key), Some(entry), "round {round}: {key:#x}");
                }
                let mut small = vec![false; 8192];
                for &(key, _) in &known {
                    let first = (key.wrapping_mul(0x9E37_79B1) >> 19) as usize;
                    match (0..8).map(|p| (first + p) % 8192).find(|&e| !small[e]) {
                        Some(e) => small[e] = true,
                        None => old_refused += 1,
                    }
                }
            }
        }
        assert!(cycles > 30_000, "{cycles} bottom levels came and went");
        assert_eq!(turned_down, 0);
        for &(key, entry) in &known {
            assert_eq!(found(&keys, key), Some(entry));
        }
        // What came and went left no entries that only lengthen looks: an
        // entry given up stays so only ahead of one that is taken or was.
        // A look for a bottom level the table does not know stays short.
        let mut looked = 0;
        for n in 0..10_000u32 {
            let first = table_place(0x7000_0000 + 977 * n);
            looked += (0..PROBES).take_while(|&p| keys[(first + p) % TABLE] != 0).count();
        }
        assert!(looked < 5_000, "{looked} entries looked past in 10,000 looks for what is not there");
        for e in 0..TABLE {
            if keys[e] == GONE {
                assert_ne!(keys[(e + 1) % TABLE], 0, "entry {e}");
            }
        }
        // The table as it was (8,192 entries, eight places) did turn some
        // down under the same churn, which is what the live run showed.
        assert!(old_refused > 0, "the old table held all of them");
    }

    /// Under want of memory the longest unfound structures go first, and
    /// only as many as were turned down for.
    #[test]
    fn want_of_memory_takes_the_longest_unfound_first() {
        let structures = vec![(10, 100), (70, 100), (200, 100), (500, 100), (2_000, 100)];
        assert_eq!(pressed_limit(structures.clone(), 0), UNWALKED);
        // (What no mirror found for UNWALKED frames goes anyway, and frees
        // nothing counted here.)
        assert_eq!(pressed_limit(structures.clone(), 50), 500);
        assert_eq!(pressed_limit(structures.clone(), 150), 200);
        assert_eq!(pressed_limit(structures.clone(), 10_000), 70, "never what was found within PRESSED frames");
        assert_eq!(pressed_limit(vec![(10, 100)], 50), UNWALKED);
    }

    #[test]
    fn the_structures_take_more_only_of_what_the_card_spares() {
        let mb = |n: u64| n << 20;
        assert_eq!(budget(Some(mb(300)), Some(mb(8_000)), 0), mb(300), "VICTORY_RAY_MB is all they take");
        assert_eq!(budget(None, None, mb(700)), mb(FLOOR_MB));
        assert_eq!(budget(None, Some(mb(1_000)), mb(1_200)), mb(FLOOR_MB), "a card nearly full");
        assert_eq!(budget(None, Some(mb(1_500)), mb(1_200)), mb(1_200), "little to spare: what they have");
        assert_eq!(budget(None, Some(mb(2_548)), mb(768)), mb(768 + 500));
        assert_eq!(budget(None, Some(mb(2_048)), mb(1_268)), mb(1_268), "taken, the room is no longer spare");
        assert_eq!(budget(None, Some(mb(9_000)), mb(100)), mb(CEILING_MB));
    }

    #[test]
    fn the_mirror_pass_compiles() {
        let code = crate::host::compile(SOURCE, s!("mirror"), s!("cs_5_1"));
        assert!(code.is_ok(), "the mirror pass must compile");
    }

    /// A top level of the title's in a page of title memory: four
    /// instances under a box node of 32-bit floats (the root) and one of
    /// 16-bit floats.
    const AT: u64 = 0x7_0000_0000;

    fn title_memory() -> Vec<u32> {
        let mut m = vec![0u32; 0x800 / 4];
        let f = f32::to_bits;
        // The header: version 6, four instances from 0x100, the root.
        m[0] = 6;
        m[3] = 4;
        m[12] = 0x85;
        m[13] = 0x100;
        // Instances: dword 29 their parent; into their bottom levels
        // nothing but what is added (the mark in dword 14).
        for (i, parent) in [0x85u32, 0x85, 0x94, 0x85].into_iter().enumerate() {
            m[(0x100 + 128 * i) / 4 + 29] = parent;
            m[(0x100 + 128 * i) / 4 + 14] = 0x8000_0000;
        }
        // The box node of 32-bit floats at 0x400: instances 0, 1 and 3, and
        // the other box node.
        let node = 0x400 / 4;
        m[node..node + 4].copy_from_slice(&[0x26, 0x36, 0x56, 0x94]);
        let boxes: [[f32; 6]; 4] = [
            [1.0, 2.0, 3.0, 4.0, 6.0, 8.0],
            // Without bounds: every ray enters it.
            [-f32::MAX, -f32::MAX, -f32::MAX, f32::MAX, f32::MAX, f32::MAX],
            // Switched off.
            [f32::NAN, 0.0, 0.0, 1.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 10.0, 10.0, 10.0],
        ];
        for (b, bounds) in boxes.iter().enumerate() {
            for (k, x) in bounds.iter().enumerate() {
                m[node + 4 + 6 * b + k] = f(*x);
            }
        }
        // The box node of 16-bit floats at 0x480: instance 2 in a box from
        // 1, 2, 3 to 2, 4, 6.
        let node = 0x480 / 4;
        m[node..node + 4].copy_from_slice(&[0x46, u32::MAX, u32::MAX, u32::MAX]);
        m[node + 4] = 0x3C00 | 0x4000 << 16;
        m[node + 5] = 0x4200 | 0x4000 << 16;
        m[node + 6] = 0x4400 | 0x4600 << 16;
        m
    }

    /// Where the page has a bottom level of the static world, for
    /// [`with_a_bottom_level`].
    const BOTTOM: usize = 0x800;

    /// [`title_memory`] with a bottom level of two triangle nodes (the
    /// first holds one triangle, the second two), and instance 0 an instance
    /// of it: the walk enters it by twice the point, moved by 1, 2, 3.
    fn with_a_bottom_level() -> Vec<u32> {
        let mut m = title_memory();
        m.resize((BOTTOM + 0x400) / 4, 0);
        let f = f32::to_bits;
        let b = BOTTOM / 4;
        // The header: static and unpacked; triangle nodes from 0x40 to the
        // box nodes at 0xC0.
        m[b] = 0x8002_0006;
        m[b + 1] = 8;
        m[b + 2] = 0x1234_5678;
        m[b + 3] = 2;
        m[b + 10] = 0xC0;
        m[b + 12] = 0x1C;
        m[b + 13] = 0x40;
        let node = |m: &mut Vec<u32>, n: usize, v: [[f32; 3]; 4]| {
            for (k, x) in v.iter().flatten().enumerate() {
                m[b + (0x40 + 64 * n) / 4 + k] = f(*x);
            }
        };
        node(&mut m, 0, [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [f32::NAN; 3]]);
        node(&mut m, 1, [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0], [1.0, 1.0, 1.0]]);
        // (Marked as two triangles.)
        m[b + (0x40 + 64) / 4 + 12] = 0x80;
        // The box node the walk begins at, of 16-bit floats: the two
        // triangle nodes, each in a box from 0 to 1.
        let root = b + 0xC0 / 4;
        m[root..root + 4].copy_from_slice(&[0x08, 0x10, u32::MAX, u32::MAX]);
        for child in 0..2 {
            m[root + 4 + 3 * child..root + 7 + 3 * child].copy_from_slice(&[0, 0x3C00 << 16, 0x3C00 | 0x3C00 << 16]);
        }
        let i = 0x100 / 4;
        m[i + 14] = 0x4000_001C;
        m[i + 15] = ((AT + BOTTOM as u64) >> 8) as u32;
        let into = [1.0, 2.0, 3.0, 2.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 2.0];
        for (k, x) in into.iter().enumerate() {
            m[i + 16 + k] = f(*x);
        }
        // Instances 1 and 2 are of it too, so that their walks begin where
        // the card has a copy: at a node that is neither a box nor a
        // triangle node, and at the first triangle node.
        for (n, begins) in [(1, 0x8000_000E), (2, 0x8000_0008)] {
            m[(0x100 + 128 * n) / 4 + 14] = begins;
            m[(0x100 + 128 * n) / 4 + 15] = ((AT + BOTTOM as u64) >> 8) as u32;
        }
        m
    }

    /// The pass on the card: where the root is, and an instance of the
    /// host's for each of the title's (its box a little wider, a box around
    /// everything for the one without bounds, none for the one switched
    /// off); the host builds its structure of them.
    #[test]
    fn a_top_level_is_mirrored_on_the_card() {
        let Some(host) = host() else {
            return;
        };
        let Some(pass) = Pass::new(host) else {
            eprintln!("the host builds no ray-tracing structures; skipped");
            return;
        };
        let memory = with_a_bottom_level();
        let page = (AT >> 16) as usize;
        let (directory, entries) = host.shared_buffer((page as u64 + 1) * 8).expect("a directory");
        let (copy, data) = host.shared_buffer(memory.len() as u64 * 4).expect("a copy");
        let top = Top::new(host, AT, 64, 1, 0).expect("a structure");
        let (back, read) = host.shared_buffer(64 * 64 + 256).expect("a buffer to read");
        let mut bottoms = Bottoms::default();
        // SAFETY: fresh mappings of those sizes; a heap of our own with a
        // null view and the copy's.
        unsafe {
            std::ptr::write_bytes(entries, 0, (page + 1) * 8);
            entries.cast::<u32>().add(2 * page).write(1);
            std::ptr::copy_nonoverlapping(memory.as_ptr(), data.cast::<u32>(), memory.len());
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 4096,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .expect("a heap");
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let view = |elements: u32| D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV { NumElements: elements, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() },
                },
            };
            let mut at = heap.GetCPUDescriptorHandleForHeapStart();
            for n in 0..4096 {
                let of = (n == 1).then_some(&copy);
                host.device.CreateUnorderedAccessView(
                    of,
                    None::<&ID3D12Resource>,
                    Some(&view(if n == 1 { memory.len() as u32 } else { 1 })),
                    at,
                );
                at.ptr += step;
            }
            let table = heap.GetGPUDescriptorHandleForHeapStart();
            crate::host::upcheck::run(host, |l| {
                l.SetDescriptorHeaps(&[Some(heap.clone())]);
                assert!(record(l, &pass, directory.GetGPUVirtualAddress(), table, &[(1, Some(&top)), (2, None)], 0, (0, 7)));
                turn(l, &top.instances, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
                turn(l, &pass.roots, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
                l.CopyBufferRegion(&back, 0, &top.instances, 0, 64 * 64);
                l.CopyBufferRegion(&back, 64 * 64, &pass.roots, 0, 64);
            })
            .expect("the list ran");
            let words = std::slice::from_raw_parts(read.cast::<u32>(), 64 * 16 + 16);
            let floats = |i: usize| -> Vec<f32> { words[16 * i..16 * i + 12].iter().map(|&w| f32::from_bits(w)).collect() };
            // The roots: place 1 the node at 0x400 (with its pointer, the
            // first instance's node and the header), the others none.
            let root = [((AT + 0x400) >> 6) as u32, 0x85, 4, (AT >> 6) as u32];
            assert_eq!(&words[64 * 16..], &[[0; 4], root, [0; 4], [0; 4]].concat());
            let cube = pass.cube.GetGPUVirtualAddress();
            // (A box instance says why it is one as its id: the pass's `put`.)
            let cubed = |why: u32| [0xFF00_0000 | why, 0x0100_0000, cube as u32, (cube >> 32) as u32];
            // Instance 0: its box from 1, 2, 3 to 4, 6, 8, a little wider.
            let m = floats(0);
            for (axis, (low, size)) in [(1.0f32, 3.0f32), (2.0, 4.0), (3.0, 5.0)].into_iter().enumerate() {
                let (scale, moved) = (m[5 * axis], m[4 * axis + 3]);
                assert!(moved < low && moved > low - 0.05, "{m:?}");
                assert!(moved + scale > low + size && moved + scale < low + size + 0.05, "{m:?}");
            }
            assert_eq!([m[1], m[2], m[4], m[6], m[8], m[9]], [0.0; 6]);
            assert_eq!(&words[12..16], &cubed(3));
            // Instance 1 has no bounds: a box around everything.
            let m = floats(1);
            assert_eq!([m[0], m[3], m[5], m[7], m[10], m[11]], [2e9, -1e9, 2e9, -1e9, 2e9, -1e9]);
            assert_eq!(&words[28..32], &cubed(5));
            // Instance 2: the box of 16-bit floats.
            let m = floats(2);
            assert!(m[3] < 1.0 && m[3] + m[0] > 2.0 && m[7] < 2.0 && m[7] + m[5] > 4.0 && m[11] < 3.0 && m[11] + m[10] > 6.0, "{m:?}");
            assert_eq!(&words[44..48], &cubed(3));
            // Instance 3 is switched off, and there are no more.
            assert!(words[48..64 * 16].iter().all(|&w| w == 0));
            // What the pass noted: a top level of four instances.
            let notes = std::slice::from_raw_parts(pass.notes.1.add(NOTE), NOTE);
            assert_eq!(&notes[..10], &[6, 4, 0x85, 64, 1, 2, 1, 1, 0, 0]);
            // Told to, the pass switches the instance without bounds off in
            // the title's own structure, and leaves it out.
            let unbounded = data.cast::<u32>().add((0x400 + 16 + 24) / 4);
            assert_eq!(unbounded.read_volatile(), (-f32::MAX).to_bits());
            crate::host::upcheck::run(host, |l| {
                l.SetDescriptorHeaps(&[Some(heap.clone())]);
                assert!(record(l, &pass, directory.GetGPUVirtualAddress(), table, &[(1, Some(&top))], 2, (1, 7)));
                turn(l, &top.instances, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
                l.CopyBufferRegion(&back, 0, &top.instances, 0, 64 * 64);
            })
            .expect("the list ran");
            assert!(f32::from_bits(unbounded.read_volatile()).is_nan());
            assert!(words[16..32].iter().all(|&w| w == 0), "{:x?}", &words[16..32]);
            assert_eq!(&words[12..16], &cubed(3));
            assert_eq!(&words[44..48], &cubed(3));
            // Nothing else of the title's changed.
            let now = std::slice::from_raw_parts(data.cast::<u32>(), memory.len());
            assert_eq!(now.iter().zip(&memory).filter(|(a, b)| a != b).count(), 1);
            assert_eq!(notes[10], 1);
            // Asked to use the bottom levels the host has triangles of, the
            // pass tells of the one it does not find: the host gives it an
            // entry, and once the builder has left it alone a structure.
            let asked = |bottoms: &mut Bottoms, epoch: u32| {
                crate::host::upcheck::run(host, |l| {
                    l.SetDescriptorHeaps(&[Some(heap.clone())]);
                    let _kept = bottoms.record(l, &pass, directory.GetGPUVirtualAddress(), table);
                    assert!(record(l, &pass, directory.GetGPUVirtualAddress(), table, &[(1, Some(&top))], 8, (epoch, 1000 + epoch)));
                    turn(l, &top.instances, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
                    l.CopyBufferRegion(&back, 0, &top.instances, 0, 64 * 64);
                })
                .expect("the list ran");
            };
            asked(&mut bottoms, 2);
            assert_eq!(&words[12..16], &cubed(0));
            bottoms.look(&pass, host, 1000, true);
            assert_eq!((bottoms.seen.len(), bottoms.jobs.len()), (1, 0));
            // (Its memory is asked for on the card first, a frame ahead.)
            bottoms.look(&pass, host, 1000 + QUIET, true);
            assert_eq!(bottoms.jobs.len(), 0);
            bottoms.look(&pass, host, 1001 + QUIET, true);
            assert_eq!(bottoms.jobs.len(), 1);
            let (to, entry) = (bottoms.jobs[0].to, bottoms.jobs[0].entry as usize);
            assert_eq!((bottoms.jobs[0].from, bottoms.jobs[0].nodes), (0x40, 2));
            asked(&mut bottoms, 3);
            // Its triangles under the inverse of the walk's matrix: half the
            // point less 1, 2, 3.
            assert_eq!(floats(0), [0.5, 0.0, 0.0, -0.5, 0.0, 0.5, 0.0, -1.0, 0.0, 0.0, 0.5, -1.5]);
            // (Its id: the index of the bottom level's first triangle node.)
            let where_ = ((AT + BOTTOM as u64) >> 8) as u32 & 0xFF_FFFF;
            assert_eq!(&words[12..16], &[0xFF00_0001, 0x0100_0000 | where_, to as u32, (to >> 32) as u32]);
            let in_table = std::slice::from_raw_parts(pass.table.1.add(entry * ENTRY), 4);
            assert_eq!(in_table, &[((AT + BOTTOM as u64) >> 8) as u32, to as u32, (to >> 32) as u32, 1]);
            // The other instances as before.
            assert!(words[16..32].iter().all(|&w| w == 0));
            assert_eq!(&words[44..48], &cubed(3));
            // A header that changed: the structure is not the bottom
            // level's any more, and the instance is its box again.
            data.cast::<u32>().add(BOTTOM / 4 + 2).write_volatile(0x8765_4321);
            asked(&mut bottoms, 4);
            assert_eq!(&words[12..16], &cubed(0));
            // An instance whose walk begins at a node the card has no copy
            // of holds nothing for now (a walk reads zeros there), and the
            // host is asked for the page. One whose walk begins at a
            // triangle node without a triangle holds nothing either.
            let instance = |n: usize| data.cast::<u32>().add((0x100 + 128 * n) / 4);
            instance(2).add(15).write_volatile(0x1_0000 >> 8);
            for k in 0..12 {
                data.cast::<u32>().add((BOTTOM + 0x100) / 4 + k).write_volatile(f32::NAN.to_bits());
            }
            instance(0).add(14).write_volatile(0x4000_0020);
            let lacks = std::slice::from_raw_parts(pass.notes.1.add(LACK_AT), LACKS);
            assert!(lacks.iter().all(|&page| page == 0), "{lacks:x?}");
            asked(&mut bottoms, 5);
            assert!(words[..16].iter().all(|&w| w == 0), "{:x?}", &words[..16]);
            assert!(words[32..48].iter().all(|&w| w == 0), "{:x?}", &words[32..48]);
            assert_eq!(lacks.iter().filter(|&&page| page != 0).collect::<Vec<_>>(), [&1], "the page at 0x10000");
            // A triangle with vertices that are numbers, however large, is
            // one a walk may hit: the instance stays (its box in the tree).
            let huge = [[0.0f32, 0.0, 0.0], [1e35, 0.0, 0.0], [0.0, f32::INFINITY, 0.0]];
            for (k, x) in huge.iter().flatten().enumerate() {
                data.cast::<u32>().add((BOTTOM + 0x100) / 4 + k).write_volatile(x.to_bits());
            }
            asked(&mut bottoms, 6);
            assert_eq!(&words[12..16], &cubed(3));
        }
    }
}
