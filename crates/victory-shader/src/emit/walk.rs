//! The title's walks of its ray-tracing structures, done by the host's own
//! ray-tracing hardware (`VICTORY_HW_RT=1`; off unless set).
//!
//! The title traces rays with a loop of its own, compiled into its trace
//! programs (the console kit's "standalone traverse", short stack): it keeps
//! a stack of node pointers, and for each node asks the node test
//! ([`super::intersect`]) which of a box node's four children the ray enters,
//! or where the ray meets a triangle node's triangle. Translated as it
//! stands, a walk tests some 150 box nodes, each of them read out of title
//! memory and tested with ordinary arithmetic.
//!
//! The loop cannot be taken out of a program (it is the title's code, and
//! what a hit is worth, which triangles a ray may pass through, what is read
//! of the hit afterwards differs from program to program). But the loop only
//! goes where the node test sends it. So the node test **answers a box test
//! with children of its own choosing**, and the host's hardware finds them:
//!
//! - At the test of a top-level structure's root (the host keeps a structure
//!   of its own for it, `victory-gpu` `rays.rs`, and says where the roots
//!   are: [`SLOT_RAY_ROOTS`]) a ray query begins. The answer is "two children:
//!   the instance of the nearest thing found, and the rest", where *the rest*
//!   is a pointer no walk of the title's comes by otherwise: the root's own,
//!   with the other kind of box node in its low bits.
//! - The title's loop goes to the instance first (its own code looks at the
//!   mask, changes the ray into the instance's space, sets the flags), and
//!   tests the node the instance's walk begins at. That test is answered with
//!   one child: the triangle node the host's hardware found. The loop tests
//!   that triangle with the node test proper (the title's own node, its own
//!   arithmetic) and takes or leaves the hit as it always does.
//! - Then the loop pops *the rest* and tests it: the query goes on to its
//!   next candidate, or says there is none (no child), and the walk ends.
//!
//! So a walk is three or four node tests per thing the ray might hit, not
//! 150, and everything a program does with a hit is the title's as before:
//! which hits count, the distance, the barycentrics, the pointers it reads
//! the material by afterwards.
//!
//! What the host's structure holds for an instance of the title's is either
//! the triangles of its bottom level (then a candidate names a triangle
//! node), or a box around it (a bottom level the host has no triangles of:
//! what moves, what was just loaded). For a box the test of the instance's
//! first node is not answered: **the title's walk of that bottom level runs
//! as it stands**, with the node test proper, and comes back to *the rest*.
//!
//! How the query hears of a hit the title took: the title's loop passes the
//! distance to its nearest hit so far as the ray's extent with every test.
//! When that is shorter at the test of *the rest* than it was when the
//! candidate was given out, the candidate was taken, and it is committed in
//! the query, so the hardware leaves out what lies behind it.
//!
//! The title's stack is a ring of 16; when a walk of a bottom level loses
//! *the rest* out of it, the title's loop finds its way by the parents (the
//! instance's parent node in the top level is tested again, and the children
//! after the instance are gone to): such a test of a box node of the top
//! level is answered "the instance, and the rest", after which the loop goes
//! on with the rest.
//!
//! `VICTORY_HW_RT_VERIFY=1` instead leaves the walks alone and asks the host's
//! structure about every triangle a walk hits: is something there at that
//! distance (a triangle, or the box of the instance the walk is in)? What is
//! not is counted and noted ([`SLOT_RAY_COUNTS`]): the host's structure lacks
//! it, and a hardware walk would not find it.

use super::super::shader::{RAY_ROOTS, SLOT_RAY_COUNTS, SLOT_RAY_ROOTS, USER_RAY_VIEWS, flags};
use super::intersect::Ray;
use super::{Attr, Bin, Cast, Lower, Term, V, pred};
use crate::bvh;
use crate::native::RootType;

/// [`mode`]: the node test answers from the host's hardware.
pub(crate) const HARDWARE: u32 = 1;
/// [`mode`]: the walks stay, and every triangle hit is looked for in the
/// host's structure.
pub(crate) const VERIFY: u32 = 2;
/// [`mode`]: what the hardware walks do is counted.
pub(crate) const COUNT: u32 = 4;

/// Dwords of a root's entry in the [`SLOT_RAY_ROOTS`] buffer: the root
/// node's title address in 64-byte units (0: none), its node pointer, the
/// first instance's node index, and the header's address in 64-byte units.
pub const ROOT_DWORDS: u32 = 4;
/// Counts in the [`SLOT_RAY_COUNTS`] buffer ahead of the records.
pub const COUNTS: u32 = 16;
/// The first of the counts of box candidates by why the instance is a box,
/// and how many there are (the last of them takes every higher number).
const BOX_WHYS_AT: u32 = 10;
const BOX_WHYS: u32 = 6;
const _: () = assert!(BOX_WHYS_AT + BOX_WHYS <= COUNTS);
/// Records of triangles the host's structure lacks, and the dwords of one:
/// the instance node's address in 64-byte units, the triangle node's
/// (likewise) and the node pointer's kind, the distance, the ray's extent,
/// and the ray's origin and direction... the first three of each.
pub const RECORDS: u32 = 32;
pub const RECORD_DWORDS: u32 = 8;

#[cfg(test)]
thread_local! {
    /// A test's choice for [`mode`], for its thread only.
    pub(in crate::emit) static TEST_MODE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// How a compute program that walks the title's structures in title memory
/// is translated: `VICTORY_HW_RT=1` [`HARDWARE`], `VICTORY_HW_RT_VERIFY=1`
/// [`VERIFY`] (instead of it), `VICTORY_HW_RT_COUNT=1` [`COUNT`]. Part of the
/// key of such a program's translation in the shader cache, and of no
/// other's.
pub fn mode() -> u32 {
    #[cfg(test)]
    if let Some(mode) = TEST_MODE.get() {
        return mode;
    }
    static MODE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let on = |name: &str| std::env::var_os(name).is_some_and(|v| v != "0" && !v.is_empty());
        if on("VICTORY_HW_RT_VERIFY") {
            VERIFY
        } else if on("VICTORY_HW_RT") {
            HARDWARE | if on("VICTORY_HW_RT_COUNT") { COUNT } else { 0 }
        } else {
            0
        }
    })
}

/// What a walking program keeps of its walk: the ray query, a thread's
/// variables, and the roots as each thread read them when it began.
#[derive(Clone, Copy)]
pub(super) struct Walk {
    query: V,
    /// 0: no walk of the host's goes on; n + 1: one of root n.
    active: V,
    /// The triangle node to answer the next box test below the top level
    /// with (0: none; a bottom level's node 0 is its header, and the host
    /// makes structures only of triangle nodes behind it).
    pending: V,
    /// The instance of the candidate given out last, its node pointer.
    instance: V,
    /// The candidate given out last: 0 none, 1 a triangle, 2 a box.
    kind: V,
    /// The ray's extent when it was given out, and at the last box test.
    extent: V,
    seen: V,
    /// The walk's ray in the top level's space: origin and direction.
    ray: [V; 6],
    /// The address (in 64-byte units) of the instance node tested last.
    entered: V,
    roots: [[V; ROOT_DWORDS as usize]; RAY_ROOTS as usize],
}

impl<'a> Lower<'a> {
    /// Whether this program's node tests are a walk's that the host's
    /// hardware can do or look at ([`mode`]): a compute program that walks
    /// (the structure builder's programs test no rays, and a query in a
    /// pixel or mesh program has not been looked at).
    pub(super) fn walk_mode(&self) -> u32 {
        if self.s.threads.is_some() && self.s.mesh.is_none() && !self.s.pixel && !crate::spill::is_spilled(self.x.native) {
            mode()
        } else {
            0
        }
    }

    /// The program's one ray query object (made in the entry block: every
    /// query of the program runs to its end, or is left, before the next
    /// begins), the thread's variables, and the roots a walk begins at,
    /// read in the entry block.
    fn walk(&mut self) -> Walk {
        if let Some(w) = self.walk {
            return w;
        }
        let handle = self.s.root_srv_handle(SLOT_RAY_ROOTS);
        // RAY_FLAG_FORCE_NON_OPAQUE: every triangle the ray meets is a
        // candidate, and the title's own code says whether it is a hit.
        let (block, non_opaque, i32t) = (self.s.entry, self.s.m.i32(2), self.s.t.i32);
        let query = self.s.op(block, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[non_opaque]);
        let (zero, fzero) = (self.s.m.i32(0), self.s.m.f32(0));
        let (none, all, align) = (self.s.m.undef(i32t), self.s.m.i8(15), self.s.m.i32(4));
        let res = self.s.t.res_ret;
        let roots = std::array::from_fn(|n| {
            let at = self.s.m.i32(4 * ROOT_DWORDS * n as u32);
            let loaded = self.s.op(block, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[handle, at, none, all, align]);
            std::array::from_fn(|k| {
                let bits = self.s.m.extract(block, loaded, k as u32);
                self.s.m.cast(block, Cast::Bitcast, bits, i32t)
            })
        });
        let names = ["walk_ox", "walk_oy", "walk_oz", "walk_dx", "walk_dy", "walk_dz"];
        let w = Walk {
            query,
            active: self.s.m.variable("walk_active", zero),
            pending: self.s.m.variable("walk_pending", zero),
            instance: self.s.m.variable("walk_instance", zero),
            kind: self.s.m.variable("walk_kind", zero),
            extent: self.s.m.variable("walk_extent", fzero),
            seen: self.s.m.variable("walk_seen", fzero),
            ray: names.map(|name| self.s.m.variable(name, fzero)),
            entered: self.s.m.variable("walk_entered", zero),
            roots,
        };
        self.s.flags |= flags::RAY_QUERIES;
        self.walk = Some(w);
        w
    }

    /// Adds `by` to dword `n` of the counts ([`SLOT_RAY_COUNTS`]): the value
    /// before.
    fn walk_count(&mut self, n: u32, by: V) -> V {
        let byte = self.s.m.i32(4 * n);
        self.walk_count_at(byte, by)
    }

    /// Adds `by` to the count at `byte` of the counts: the value before.
    fn walk_count_at(&mut self, byte: V, by: V) -> V {
        let h = self.s.root_uav_handle(SLOT_RAY_COUNTS);
        let i32t = self.s.t.i32;
        let (add, none) = (self.s.m.i32(0), self.s.m.undef(i32t));
        self.s
            .op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, add, byte, none, none, by])
    }

    /// The address at `low`/`high` in 64-byte units (title memory lies below
    /// 2^38).
    fn walk_key(&mut self, low: V, high: V) -> V {
        let c = self.cur;
        let (k6, k26) = (self.s.m.i32(6), self.s.m.i32(26));
        let key_low = self.s.m.bin(c, Bin::LShr, low, k6);
        let key_high = self.s.m.bin(c, Bin::Shl, high, k26);
        self.s.m.bin(c, Bin::Or, key_low, key_high)
    }

    /// Which root the node at `key` is: whether it is one, its number, and
    /// its entry's dwords.
    fn walk_root(&mut self, w: &Walk, key: V) -> (V, V, [V; ROOT_DWORDS as usize]) {
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let mut which = zero;
        let mut entry = [zero; ROOT_DWORDS as usize];
        let mut any = self.s.m.bool(false);
        for (n, root) in w.roots.iter().enumerate() {
            let is = self.s.m.cmp(c, pred::EQ, key, root[0]);
            let there = self.s.m.cmp(c, pred::NE, root[0], zero);
            let is = self.s.m.bin(c, Bin::And, is, there);
            let n = self.s.m.i32(n as u32);
            which = self.s.m.select(c, is, n, which);
            for (e, &word) in entry.iter_mut().zip(root) {
                *e = self.s.m.select(c, is, word, *e);
            }
            any = self.s.m.bin(c, Bin::Or, any, is);
        }
        (any, which, entry)
    }

    /// The entry's dwords of root `number` (computed).
    fn walk_entry(&mut self, w: &Walk, number: V) -> [V; ROOT_DWORDS as usize] {
        let c = self.cur;
        let mut entry = w.roots[0];
        for (n, root) in w.roots.iter().enumerate().skip(1) {
            let n = self.s.m.i32(n as u32);
            let is = self.s.m.cmp(c, pred::EQ, number, n);
            for (e, &word) in entry.iter_mut().zip(root) {
                *e = self.s.m.select(c, is, word, *e);
            }
        }
        entry
    }

    /// Whether a ray can be given to the host's hardware: finite, and going
    /// somewhere (ordered compares: a NaN is neither).
    fn walk_finite(&mut self, ray: &Ray) -> V {
        let c = self.cur;
        let (most, fzero) = (self.s.m.f32(f32::MAX.to_bits()), self.s.m.f32(0));
        let mut fine = self.s.m.bool(true);
        let mut length = fzero;
        for &x in ray.origin.iter().chain(&ray.direction) {
            let size = self.unary(6, x);
            let finite = self.s.m.cmp(c, pred::OLE, size, most);
            fine = self.s.m.bin(c, Bin::And, fine, finite);
        }
        for &x in &ray.direction {
            let size = self.unary(6, x);
            length = self.binary(35, length, size);
        }
        let goes = self.s.m.cmp(c, pred::OGT, length, fzero);
        self.s.m.bin(c, Bin::And, fine, goes)
    }

    /// Whether `ray` is, bit for bit, the one the walk began with.
    fn walk_same_ray(&mut self, w: &Walk, ray: &Ray) -> V {
        let c = self.cur;
        let mut same = self.s.m.bool(true);
        for (&x, &kept) in ray.origin.iter().chain(&ray.direction).zip(&w.ray) {
            let kept = self.s.m.load(c, kept);
            let (a, b) = (self.as_int(x), self.as_int(kept));
            let is = self.s.m.cmp(c, pred::EQ, a, b);
            same = self.s.m.bin(c, Bin::And, same, is);
        }
        same
    }

    /// The handle of the host's structure for root `which`.
    fn walk_structure(&mut self, block: usize, views: V, which: V) -> V {
        let slot = self.s.m.bin(block, Bin::Add, views, which);
        // (A slot of the host's own run in the heap: no clamp to the null
        // slot. Lanes may walk different structures.)
        self.s.heap_handle_at(block, slot, false, true, (16, 0), true)
    }

    /// A box test of a hardware walk ([`HARDWARE`]): whether it is answered
    /// here, and the four result dwords if so (else the node test proper is
    /// to run). `pointer` is the node pointer's low dword, `low`/`high` the
    /// node's title address. Goes on in another block.
    pub(super) fn walk_boxes(&mut self, pointer: V, low: V, high: V, ray: &Ray) -> (V, [V; 4]) {
        let w = self.walk();
        let counts = self.walk_mode() & COUNT != 0;
        let c = self.cur;
        let (i32t, f32t, i1t, void) = (self.s.t.i32, self.s.t.f32, self.s.t.i1, self.s.t.void);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let f = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
        let (zero, one, two, seven, none) = (k(self, 0), k(self, 1), k(self, 2), k(self, 7), k(self, bvh::NONE));
        let (yes, no) = (self.s.m.bool(true), self.s.m.bool(false));
        let not = |l: &mut Self, v: V| l.s.m.bin(c, Bin::Xor, v, yes);
        let key = self.walk_key(low, high);
        let (any, which, root) = self.walk_root(&w, key);
        let views = self.host_word(RootType::Other(USER_RAY_VIEWS), 0, 0);
        let on = self.s.m.cmp(c, pred::NE, views, zero);
        // The root itself (the same kind of node in the pointer's low bits)
        // or the rest (the other kind).
        let differs = self.s.m.bin(c, Bin::Xor, pointer, root[1]);
        let differs = self.s.m.bin(c, Bin::And, differs, seven);
        let itself = self.s.m.cmp(c, pred::EQ, differs, zero);
        let itself = self.s.m.bin(c, Bin::And, any, itself);
        let active = self.s.m.load(c, w.active);
        let number = self.s.m.bin(c, Bin::Add, which, one);
        let mine = self.s.m.cmp(c, pred::EQ, active, number);
        let mine = self.s.m.bin(c, Bin::And, any, mine);
        let kind = self.s.m.load(c, w.kind);
        let boxed = self.s.m.cmp(c, pred::EQ, kind, two);
        // The root tested again in the walk of a bottom level that lost the
        // rest out of the title's stack: the loop comes up by the parents.
        // (A walk that begins has another ray, or a longer extent.)
        let seen = self.s.m.load(c, w.seen);
        let shorter = self.s.m.cmp(c, pred::OLE, ray.extent, seen);
        let same = self.walk_same_ray(&w, ray);
        let again = self.s.m.bin(c, Bin::And, itself, mine);
        let again = self.s.m.bin(c, Bin::And, again, boxed);
        let again = self.s.m.bin(c, Bin::And, again, shorter);
        let again = self.s.m.bin(c, Bin::And, again, same);
        let not_again = not(self, again);
        let begins = self.s.m.bin(c, Bin::And, itself, not_again);
        let other = not(self, itself);
        let rest = self.s.m.bin(c, Bin::And, mine, other);
        // A box node of the walk's top level that is not its root: likewise.
        let walking = self.s.m.cmp(c, pred::NE, active, zero);
        let slot = self.s.m.bin(c, Bin::Sub, active, one);
        let own = self.walk_entry(&w, slot);
        let from = self.s.m.cmp(c, pred::IUGE, key, own[3]);
        let before = self.s.m.cmp(c, pred::IULT, key, own[0]);
        let inside = self.s.m.bin(c, Bin::And, from, before);
        let inside = self.s.m.bin(c, Bin::And, inside, walking);
        let not_any = not(self, any);
        let inside = self.s.m.bin(c, Bin::And, inside, not_any);
        let up = self.s.m.bin(c, Bin::Or, inside, again);
        // Below the top level: the triangle node the hardware found, once.
        let pending = self.s.m.load(c, w.pending);
        let waits = self.s.m.cmp(c, pred::NE, pending, zero);
        let outside = not(self, inside);
        let waits = self.s.m.bin(c, Bin::And, waits, outside);
        let waits = self.s.m.bin(c, Bin::And, waits, not_any);
        let fine = self.walk_finite(ray);
        self.s.m.store(c, w.seen, ray.extent);
        let asks = self.s.m.bin(c, Bin::Or, begins, rest);
        let (query, begin, dead, trace, more) =
            (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        let (took, take, boxed_block, take_box, next) =
            (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        let (candidate, end, others, climb, below, give, done) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        self.s.m.terminate(c, Term::CondBr(asks, query, others));
        self.s.m.terminate(query, Term::CondBr(begins, begin, more));

        // A walk begins: nothing is kept of an earlier one.
        self.cur = begin;
        self.s.m.store(begin, w.pending, zero);
        self.s.m.store(begin, w.kind, zero);
        self.s.m.store(begin, w.instance, zero);
        for (&x, &kept) in ray.origin.iter().chain(&ray.direction).zip(&w.ray) {
            self.s.m.store(begin, kept, x);
        }
        self.s.m.terminate(begin, Term::CondBr(on, trace, dead));
        // No structure of the host's for it this time: the title's walk as
        // it stands.
        self.s.m.store(dead, w.active, zero);
        self.s.m.terminate(dead, Term::Br(done));
        // As far as the extent and a little more (the title's own test says
        // what lies inside it); never backwards. A ray the hardware cannot
        // be given meets nothing: the query is asked along no length.
        self.cur = trace;
        let (wider, more_far, most, fzero) = (f(self, 1.0 + 1.0 / 4096.0), f(self, 1e-3), f(self, f32::MAX), f(self, 0.0));
        let far = self.s.m.bin(trace, Bin::Mul, ray.extent, wider);
        let far = self.s.m.bin(trace, Bin::Add, far, more_far);
        // (The smaller, then the larger: a NaN extent becomes the bound.)
        let far = self.binary(36, far, most);
        let far = self.binary(35, far, fzero);
        let far = self.s.m.select(trace, fine, far, fzero);
        let handle = self.walk_structure(trace, views, which);
        let (flags_none, all) = (k(self, 0), k(self, 0xff));
        let mut ask = vec![w.query, handle, flags_none, all];
        for &x in &ray.origin {
            ask.push(self.s.m.select(trace, fine, x, fzero));
        }
        ask.push(fzero);
        let unit = [f(self, 1.0), fzero, fzero];
        for (&x, &u) in ray.direction.iter().zip(&unit) {
            ask.push(self.s.m.select(trace, fine, x, u));
        }
        ask.push(far);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &ask);
        self.s.m.store(trace, w.active, number);
        if counts {
            self.walk_count(0, one);
        }
        self.s.m.terminate(trace, Term::Br(next));

        // The rest: was the candidate given out last taken by the title?
        // Its extent is shorter then. A triangle is committed where the
        // hardware met it, if that is no nearer than the title's hit (the
        // title's loop tests a node's second triangle with its first, and
        // may have taken that one); a box at the title's distance.
        self.cur = more;
        let given = self.s.m.load(more, w.extent);
        let shrank = self.s.m.cmp(more, pred::OLT, ray.extent, given);
        let triangle = self.s.m.cmp(more, pred::EQ, kind, one);
        let triangle = self.s.m.bin(more, Bin::And, triangle, shrank);
        let boxed_now = self.s.m.bin(more, Bin::And, boxed, shrank);
        self.s.m.store(more, w.pending, zero);
        self.s.m.terminate(more, Term::CondBr(triangle, took, boxed_block));
        self.cur = took;
        let met = self.s.op(took, "rayQuery_StateScalar.f32", Attr::NoUnwind, f32t, 199, &[w.query]);
        let (narrower, less) = (f(self, 1.0 - 1.0 / 4096.0), f(self, 1e-4));
        let least = self.s.m.bin(took, Bin::Mul, ray.extent, narrower);
        let least = self.s.m.bin(took, Bin::Sub, least, less);
        let behind = self.s.m.cmp(took, pred::OGE, met, least);
        self.s.m.terminate(took, Term::CondBr(behind, take, next));
        self.s
            .op(take, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[w.query]);
        self.s.m.terminate(take, Term::Br(next));
        self.s.m.terminate(boxed_block, Term::CondBr(boxed_now, take_box, next));
        self.cur = take_box;
        let at = self.binary(35, ray.extent, fzero);
        self.s
            .op(take_box, "rayQuery_CommitProceduralPrimitiveHit", Attr::NoUnwind, void, 183, &[w.query, at]);
        self.s.m.terminate(take_box, Term::Br(next));

        // The next thing the ray might hit.
        self.cur = next;
        let going = self.s.op(next, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[w.query]);
        self.s.m.terminate(next, Term::CondBr(going, candidate, end));
        self.cur = candidate;
        let state = |l: &mut Self, opcode: u32| l.s.op(candidate, "rayQuery_StateScalar.i32", Attr::NoUnwind, i32t, opcode, &[w.query]);
        let (kind_now, index, id, primitive) = (state(self, 185), state(self, 201), state(self, 202), state(self, 204));
        // The instance's node: two nodes each from the first.
        let (k3, six) = (k(self, 3), k(self, 6));
        let node = self.s.m.bin(candidate, Bin::Shl, index, one);
        let node = self.s.m.bin(candidate, Bin::Add, node, root[2]);
        let node = self.s.m.bin(candidate, Bin::Shl, node, k3);
        let instance = self.s.m.bin(candidate, Bin::Or, node, six);
        // The triangle node: the bottom level's first (the host's instance
        // carries its index as the id) and two triangles to a node. Always
        // the pointer of the node's first triangle: the title's loop goes on
        // to the second itself where the node has two, and the triangles of
        // the host's lie a hair off the title's (its matrix is the inverse
        // of the title's, taken twice), so a ray at the edge the two share
        // may meet the other one there.
        let is_triangle = self.s.m.cmp(candidate, pred::EQ, kind_now, zero);
        let leaf = self.s.m.bin(candidate, Bin::LShr, primitive, one);
        let leaf = self.s.m.bin(candidate, Bin::Add, leaf, id);
        let leaf = self.s.m.bin(candidate, Bin::Shl, leaf, k3);
        let pending_now = self.s.m.select(candidate, is_triangle, leaf, zero);
        let kind_kept = self.s.m.select(candidate, is_triangle, one, two);
        self.s.m.store(candidate, w.pending, pending_now);
        self.s.m.store(candidate, w.kind, kind_kept);
        self.s.m.store(candidate, w.instance, instance);
        self.s.m.store(candidate, w.extent, ray.extent);
        let rest_pointer = self.s.m.bin(candidate, Bin::Xor, root[1], one);
        if counts {
            let triangles = self.s.m.cast(candidate, Cast::ZExt, is_triangle, i32t);
            self.walk_count(1, triangles);
            let boxes = self.s.m.bin(candidate, Bin::Sub, one, triangles);
            self.walk_count(2, boxes);
            // A box by why it is one: the host's instance says as its id
            // (`victory-gpu`, `rays.rs`, the pass's `put`), counts
            // [`BOX_WHYS_AT`] on.
            let (last, first) = (k(self, BOX_WHYS - 1), k(self, BOX_WHYS_AT));
            let why = self.binary_u(40, id, last);
            let at = self.s.m.bin(candidate, Bin::Add, why, first);
            let byte = self.s.m.bin(candidate, Bin::Shl, at, two);
            self.walk_count_at(byte, boxes);
        }
        self.s.m.terminate(candidate, Term::Br(done));
        // Nothing more: no child, and the title's stack is empty.
        self.cur = end;
        self.s.m.store(end, w.kind, zero);
        self.s.m.store(end, w.active, zero);
        if counts {
            self.walk_count(7, one);
        }
        self.s.m.terminate(end, Term::Br(done));

        // By the parents: the instance the walk was in, and the rest.
        self.s.m.terminate(others, Term::CondBr(up, climb, below));
        self.cur = climb;
        let was_in = self.s.m.load(climb, w.instance);
        let rest_of_own = self.s.m.bin(climb, Bin::Xor, own[1], one);
        if counts {
            self.walk_count(3, one);
        }
        self.s.m.terminate(climb, Term::Br(done));
        // Below the top level.
        self.s.m.terminate(below, Term::CondBr(waits, give, done));
        self.s.m.store(give, w.pending, zero);
        self.s.m.terminate(give, Term::Br(done));

        self.cur = done;
        let answered = self.s.m.phi(done, i1t);
        self.s.m.set_phi(
            answered,
            vec![(no, dead), (yes, candidate), (yes, end), (yes, climb), (yes, give), (no, below)],
        );
        let ids = [
            [none, instance, none, was_in, pending, none],
            [none, rest_pointer, none, rest_of_own, none, none],
        ];
        let mut out = [none; 4];
        for (o, values) in out.iter_mut().zip(ids) {
            let phi = self.s.m.phi(done, i32t);
            let from = [dead, candidate, end, climb, give, below];
            self.s.m.set_phi(phi, values.into_iter().zip(from).collect());
            *o = phi;
        }
        (answered, out)
    }

    /// [`VERIFY`], at a box test: a walk that begins at a root the host has
    /// a structure for is noted with its ray; at any other root none goes on.
    /// Goes on in another block.
    pub(super) fn walk_notes_root(&mut self, pointer: V, low: V, high: V, ray: &Ray) {
        let w = self.walk();
        let c = self.cur;
        let (zero, one, seven) = (self.s.m.i32(0), self.s.m.i32(1), self.s.m.i32(7));
        let key = self.walk_key(low, high);
        let (any, which, root) = self.walk_root(&w, key);
        let views = self.host_word(RootType::Other(USER_RAY_VIEWS), 0, 0);
        let on = self.s.m.cmp(c, pred::NE, views, zero);
        let differs = self.s.m.bin(c, Bin::Xor, pointer, root[1]);
        let differs = self.s.m.bin(c, Bin::And, differs, seven);
        let itself = self.s.m.cmp(c, pred::EQ, differs, zero);
        let begins = self.s.m.bin(c, Bin::And, any, itself);
        let fine = self.walk_finite(ray);
        let asks = self.s.m.bin(c, Bin::And, on, fine);
        let number = self.s.m.bin(c, Bin::Add, which, one);
        let number = self.s.m.select(c, asks, number, zero);
        let active = self.s.m.load(c, w.active);
        let active = self.s.m.select(c, begins, number, active);
        self.s.m.store(c, w.active, active);
        for (&x, &kept) in ray.origin.iter().chain(&ray.direction).zip(&w.ray) {
            let was = self.s.m.load(c, kept);
            let now = self.s.m.select(c, begins, x, was);
            self.s.m.store(c, kept, now);
        }
        // (Counted in a block of its own: most box tests begin nothing, and
        // an atomic add at each of them was most of a frame's time.)
        let begun = self.s.m.bin(c, Bin::And, begins, asks);
        let (count, after) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(begun, count, after));
        self.cur = count;
        self.walk_count(0, one);
        self.s.m.terminate(count, Term::Br(after));
        self.cur = after;
    }

    /// [`VERIFY`], at a test of a node that is neither box nor triangle: an
    /// instance node's address is kept (the title's loop tests the instance
    /// it goes into).
    pub(super) fn walk_notes_instance(&mut self, kind: V, low: V, high: V) {
        let w = self.walk();
        let c = self.cur;
        let six = self.s.m.i32(6);
        let key = self.walk_key(low, high);
        let is = self.s.m.cmp(c, pred::EQ, kind, six);
        let was = self.s.m.load(c, w.entered);
        let now = self.s.m.select(c, is, key, was);
        self.s.m.store(c, w.entered, now);
    }

    /// [`VERIFY`], after a triangle test: a hit inside the ray's extent is
    /// looked for in the host's structure, along the walk's ray some way
    /// before and behind the hit's distance. Found is a triangle of this
    /// very triangle node (the host's instance says where its bottom level
    /// is and where that one's triangle nodes begin: a hardware walk would
    /// send the title's loop to this node), or the box of the instance the
    /// walk is in (whose bottom level a hardware walk leaves to the title's
    /// loop). Anything else is counted, and the first [`RECORDS`] noted.
    /// Goes on in another block.
    pub(super) fn walk_checks(&mut self, triangle: &[V; 4], pointer: V, low: V, high: V, ray: &Ray) {
        let w = self.walk();
        let c = self.cur;
        let (i32t, f32t, i1t, void) = (self.s.t.i32, self.s.t.f32, self.s.t.i1, self.s.t.void);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let f = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
        let (zero, one, two) = (k(self, 0), k(self, 1), k(self, 2));
        let fzero = f(self, 0.0);
        let miss = k(self, f32::INFINITY.to_bits());
        let hit = self.s.m.cmp(c, pred::NE, triangle[0], miss);
        let (t, det) = (self.as_float(triangle[0]), self.as_float(triangle[1]));
        let t = self.s.m.bin(c, Bin::SDiv, t, det);
        let ahead = self.s.m.cmp(c, pred::OGE, t, fzero);
        let inside = self.s.m.cmp(c, pred::OLT, t, ray.extent);
        let active = self.s.m.load(c, w.active);
        let walking = self.s.m.cmp(c, pred::NE, active, zero);
        let mut asks = self.s.m.bin(c, Bin::And, hit, ahead);
        asks = self.s.m.bin(c, Bin::And, asks, inside);
        asks = self.s.m.bin(c, Bin::And, asks, walking);
        let (ask, turn, candidate, over, lacks, after) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        // (Only where the instance the walk is in lies in the top level
        // that was seen to begin: a walk that began unseen is not this
        // ray's, and is counted apart.)
        let slot = self.s.m.bin(c, Bin::Sub, active, one);
        let own = self.walk_entry(&w, slot);
        let entered = self.s.m.load(c, w.entered);
        let from = self.s.m.cmp(c, pred::IUGE, entered, own[3]);
        let before = self.s.m.cmp(c, pred::IULT, entered, own[0]);
        let ours = self.s.m.bin(c, Bin::And, from, before);
        let (seen_block, unseen) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(asks, seen_block, after));
        self.s.m.terminate(seen_block, Term::CondBr(ours, ask, unseen));
        self.cur = unseen;
        self.walk_count(9, one);
        self.s.m.terminate(unseen, Term::Br(after));
        self.cur = ask;
        let views = self.host_word(RootType::Other(USER_RAY_VIEWS), 0, 0);
        let handle = self.walk_structure(ask, views, slot);
        let (wider, narrower, more) = (f(self, 1.0 + 1.0 / 8.0), f(self, 1.0 - 1.0 / 8.0), f(self, 0.25));
        let near = self.s.m.bin(ask, Bin::Mul, t, narrower);
        let near = self.s.m.bin(ask, Bin::Sub, near, more);
        let near = self.binary(35, near, fzero);
        let far = self.s.m.bin(ask, Bin::Mul, t, wider);
        let far = self.s.m.bin(ask, Bin::Add, far, more);
        let (flags_none, all) = (k(self, 0), k(self, 0xff));
        let mut args = vec![w.query, handle, flags_none, all];
        let mut kept = Vec::with_capacity(6);
        for &variable in &w.ray {
            kept.push(self.s.m.load(ask, variable));
        }
        args.extend(&kept[..3]);
        args.push(near);
        args.extend(&kept[3..]);
        args.push(far);
        self.s.op(ask, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        let node_key = self.walk_key(low, high);
        let yes = self.s.m.bool(true);
        self.s.m.terminate(ask, Term::Br(turn));
        // Bit 0: a triangle of this node there; bit 1: the box of the walk's
        // instance; bit 2: another box; bit 3: another node's triangle of
        // another instance; bit 4: one of the walk's instance.
        self.cur = turn;
        let found = self.s.m.phi(turn, i32t);
        let going = self.s.op(turn, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[w.query]);
        self.s.m.terminate(turn, Term::CondBr(going, candidate, over));
        self.cur = candidate;
        let state = |l: &mut Self, opcode: u32| l.s.op(candidate, "rayQuery_StateScalar.i32", Attr::NoUnwind, i32t, opcode, &[w.query]);
        let (kind_now, index) = (state(self, 185), state(self, 201));
        let (id, primitive, place) = (state(self, 202), state(self, 204), state(self, 214));
        let is_triangle = self.s.m.cmp(candidate, pred::EQ, kind_now, zero);
        // This triangle node: the bottom level's address in 64-byte units
        // (its low 26 bits), the first triangle node's index, and two
        // triangles to a node.
        let its_node = self.s.m.bin(candidate, Bin::LShr, primitive, one);
        let its_node = self.s.m.bin(candidate, Bin::Add, its_node, id);
        let its_base = self.s.m.bin(candidate, Bin::Shl, place, two);
        let its_node = self.s.m.bin(candidate, Bin::Add, its_node, its_base);
        let unlike = self.s.m.bin(candidate, Bin::Xor, its_node, node_key);
        let low_bits = k(self, 0x03FF_FFFF);
        let unlike = self.s.m.bin(candidate, Bin::And, unlike, low_bits);
        let this = self.s.m.cmp(candidate, pred::EQ, unlike, zero);
        let is_other = self.s.m.bin(candidate, Bin::Xor, this, yes);
        let is_other = self.s.m.bin(candidate, Bin::And, is_other, is_triangle);
        let is_triangle = self.s.m.bin(candidate, Bin::And, is_triangle, this);
        // The instance's node: two nodes each from the first, from the header.
        let node = self.s.m.bin(candidate, Bin::Shl, index, one);
        let node = self.s.m.bin(candidate, Bin::Add, node, own[2]);
        let node = self.s.m.bin(candidate, Bin::Add, node, own[3]);
        let its = self.s.m.cmp(candidate, pred::EQ, node, entered);
        let (four, eight, sixteen) = (k(self, 4), k(self, 8), k(self, 16));
        let bit = self.s.m.select(candidate, its, two, four);
        let other = self.s.m.select(candidate, its, sixteen, eight);
        let bit = self.s.m.select(candidate, is_other, other, bit);
        let bit = self.s.m.select(candidate, is_triangle, one, bit);
        let found_now = self.s.m.bin(candidate, Bin::Or, found, bit);
        self.s.m.terminate(candidate, Term::Br(turn));
        self.s.m.set_phi(found, vec![(zero, ask), (found_now, candidate)]);
        self.cur = over;
        let three = k(self, 3);
        let sound = self.s.m.bin(over, Bin::And, found, three);
        let lacking = self.s.m.cmp(over, pred::EQ, sound, zero);
        self.walk_count(4, one);
        let triangles = self.s.m.bin(over, Bin::And, found, one);
        self.walk_count(8, triangles);
        self.s.m.terminate(over, Term::CondBr(lacking, lacks, after));
        // Counted, and the first of them noted.
        self.cur = lacks;
        self.walk_count(5, one);
        let n = self.walk_count(6, one);
        let records = k(self, RECORDS - 1);
        let n = self.binary_u(40, n, records);
        let dwords = k(self, 4 * RECORD_DWORDS);
        let at = self.s.m.bin(lacks, Bin::Mul, n, dwords);
        let first = k(self, 4 * COUNTS);
        let at = self.s.m.bin(lacks, Bin::Add, at, first);
        let h = self.s.root_uav_handle(SLOT_RAY_COUNTS);
        let (iu, mask, align) = (self.s.m.undef(i32t), self.s.m.i8(15), k(self, 4));
        let (t_bits, extent_bits) = (self.as_int(t), self.as_int(ray.extent));
        let seven = k(self, 7);
        let kind = self.s.m.bin(lacks, Bin::And, pointer, seven);
        let k8 = k(self, 8);
        let found_high = self.s.m.bin(lacks, Bin::Shl, found, k8);
        let what = self.s.m.bin(lacks, Bin::Or, kind, found_high);
        self.s.op(
            lacks,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[h, at, iu, entered, node_key, what, t_bits, mask, align],
        );
        let at = self.s.m.bin(lacks, Bin::Add, at, sixteen);
        let origin: Vec<V> = kept[..3].iter().map(|&x| self.as_int(x)).collect();
        self.s.op(
            lacks,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[h, at, iu, extent_bits, origin[0], origin[1], origin[2], mask, align],
        );
        self.s.m.terminate(lacks, Term::Br(after));
        self.cur = after;
        let _ = f32t;
    }

    /// `dx.op.binary` on integers at the current block.
    fn binary_u(&mut self, op: u32, a: V, b: V) -> V {
        let i32t = self.s.t.i32;
        self.s.op(self.cur, "binary.i32", Attr::ReadNone, i32t, op, &[a, b])
    }
}
