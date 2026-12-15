//! Interned type and string pool, modelled on Zig's `InternPool.zig`.
//!
//! Storage shape:
//! - `items: Vec<Item>` — fixed-size `(tag, data)` pairs, one per
//!   interned type. `data` is either an inline payload (no payload
//!   for primitives, type id otherwise) or an index into `extra`.
//! - `extra: Vec<u32>` — variable-size payloads (struct layout
//!   blocks, anon-struct field lists, future function signatures).
//!   Dedup hashes the *content* of the extra range via
//!   `hashbrown::HashTable`, not a cloned `Box<[TypeId]>` — so adding
//!   a new variable-payload variant doesn't pay a clone-per-intern
//!   cost.
//! - String dedup uses the same `HashTable<StringId>` shape: the
//!   table stores only the handle and probes via the arena view of
//!   the bytes, so we don't carry the bytes a second time as owned
//!   `String` keys.
//! - `string_bytes: Vec<u8>` + `strings: Vec<(u32, u32)>` — a single
//!   byte arena holds every interned identifier and string literal,
//!   with `(offset, len)` pairs keyed by `StringId`. This is what
//!   lets later phases drop `&'a str` slices from `Token` and
//!   shrink HIR's `String` count.
//!
//! Primitive types live at fixed item indices (0..=9), populated by
//! `new()`. The slot order is `void, bool, int, str, float, error,
//! never, view, bytes, view` — slot 7 is the `strview` singleton,
//! `View(ViewKind::Str)` (final spec §3.1), slot 8 is `bytes` and
//! slot 9 the `bytesview` singleton, `View(ViewKind::Bytes)` (M8.4.2).
//! The `const fn` accessors (`void`, `bool_`, `int`, ...) return
//! those indices without consulting the dedup table — hot paths
//! never hash.
//!
//! `TypeId` stays a plain `Copy` newtype rather than an `enum(u32)`
//! with named primitive variants. The doc's risk register flagged
//! that the typed-enum encoding fights Rust's borrow checker; the
//! newtype keeps every other payoff and we can revisit if the
//! exhaustiveness loss bites later.

use crate::declaration::DeclId;
use hashbrown::{DefaultHashBuilder, HashTable};
use std::fmt;
use std::hash::{BuildHasher, Hasher};

// ---------- TypeId ----------

/// A compact, copyable handle to an interned type.
///
/// Primitive ids are stable: `TypeId(0..=9)` are `void`, `bool`,
/// `int`, `str`, `float`, `error`, `never`, `view(strview)`,
/// `bytes`, `view(bytesview)` (in that order; the constants
/// `ID_VOID`..`ID_BYTESVIEW` below are the
/// source of truth). Use the `const fn` accessors on `InternPool`
/// instead of constructing these directly.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct TypeId(u32);

impl TypeId {
    /// Internal handle value. Exposed for ZIR/AIR encoding (Phase 3+)
    /// where instructions reference types as raw u32s alongside
    /// other ids in the `extra` arena.
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Reconstruct a `TypeId` from a raw `u32` previously produced by
    /// [`Self::raw`]. Used by UIR/TIR decoders that pull packed
    /// payloads back out of the `extra` arena.
    pub const fn from_raw(raw: u32) -> Self {
        TypeId(raw)
    }
}

// ---------- StringId ----------

/// Handle to an interned UTF-8 byte sequence in the InternPool.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct StringId(u32);

impl StringId {
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Reconstruct a `StringId` from a raw `u32` previously produced
    /// by [`Self::raw`]. Used by UIR/TIR decoders that pull packed
    /// payloads back out of the `extra` arena.
    pub const fn from_raw(raw: u32) -> Self {
        StringId(raw)
    }

    /// Well-known attribute vocabulary (M9.1), interned at fixed ids
    /// by [`InternPool::new`] before any user string. The parser has
    /// no pool access, so it recognizes `#[derive(Eq)]` /
    /// `#[repr(C)]` by comparing against these ids. The intern order
    /// in `new` defines the ids — keep the two in sync.
    pub const ATTR_DERIVE: StringId = StringId(0);
    pub const ATTR_EQ: StringId = StringId(1);
    pub const ATTR_REPR: StringId = StringId(2);
    pub const ATTR_C: StringId = StringId(3);
}

// ---------- Internal storage ----------

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
enum Tag {
    Void,
    Bool,
    Int,
    Str,
    Bytes,
    Float,
    Error,
    Never,
    /// Read-only `{ptr, len}` projection (final spec §3.1, D1). `data`:
    /// 0 = Str, 1 = Bytes (M8.4.2), >= 2: index + 2 into
    /// `extra`, where `extra[idx]` is the element TypeId of a Slice view
    /// (uninhabited until M18 — no parametric interning yet).
    View,
    /// Anonymous struct (M10): a structural grouping of named
    /// fields with no declared identity. `data` is the index into
    /// `extra` of the layout block — the exact shape `define_struct`
    /// writes (`[name, n_fields, size, align, flags]` then per-field
    /// `[field_name, field_type, offset]`), with the interned `""`
    /// sentinel as the name and default flags — so `struct_view`
    /// reads anon structs back without knowing which tag produced
    /// them. Deduped in `type_dedup` by the ordered (name, type)
    /// field pairs.
    AnonStruct,
    /// Nominal struct (M9). Two-phase: `declare_struct` pushes the
    /// item with `data == u32::MAX` (declared, not yet defined) so
    /// self-references can be detected; `define_struct` fills `data`
    /// with the index into `extra` of the layout block.
    Struct,
    /// Nominal enum (M11). Two-phase, exactly like `Tag::Struct`:
    /// `declare_enum` pushes the item with `data == u32::MAX`;
    /// `define_enum` fills `data` with the index into `extra` of the
    /// layout block.
    Enum,
    /// Nominal single-variant error, backed by the enum layout block.
    DeclaredError,
    /// Canonical error members backed by the enum layout block. The
    /// member TypeIds follow the variant directory in `extra`.
    ErrorSet,
    /// Concrete `Ok(success)` / `Err(error_set)` enum layout.
    ErrorUnion,
    /// Inference placeholder. `data` indexes `[error_set, success]` in
    /// `extra`; it deliberately has no enum layout block.
    InferredErrorUnion,
    // Reserved for later phases — not constructed today: Func, Option.
}

#[derive(Copy, Clone, Debug)]
struct Item {
    tag: Tag,
    /// For primitives, ignored. For AnonStruct, an index into `extra`.
    data: u32,
}

// Stable indices for primitive types. `new()` interns them in this
// order so the `const fn` accessors below can return them directly.
const ID_VOID: u32 = 0;
const ID_BOOL: u32 = 1;
const ID_INT: u32 = 2;
const ID_STR: u32 = 3;
const ID_FLOAT: u32 = 4;
const ID_ERROR: u32 = 5;
const ID_NEVER: u32 = 6;
const ID_STRVIEW: u32 = 7;
const ID_BYTES: u32 = 8;
const ID_BYTESVIEW: u32 = 9;

/// Byte size of the `i32` discriminant every enum value carries at
/// offset 0 (M11 spec §2).
const ENUM_TAG_SIZE: u32 = 4;

// ---------- Public TypeKind facade ----------

/// Payload-free kind discriminator.
///
/// Variable-payload variants (Struct, AnonStruct) carry no inline
/// data here; callers fetch fields and layout via
/// [`InternPool::struct_view`]. This shape mirrors Zig's `Type.Tag`
/// and keeps the `kind` accessor allocation-free.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TypeKind {
    Void,
    Bool,
    /// Machine-word signed integer; width parameterization deferred.
    Int,
    /// Placeholder; the slice ABI is a separate change.
    Str,
    /// Owned, heap-allocated byte buffer (M8.4.2): `{ptr, len, cap}`
    /// fat pointer, same ownership rules as `Str`.
    Bytes,
    /// Non-owning, non-escaping view (final spec §3.1): `{ptr, len}`,
    /// 16 bytes. The ONLY projection variant — P1–P6 / E1–E4 apply to
    /// all inhabitants uniformly.
    View(ViewKind),
    /// IEEE-754 double-precision float (`f64`).
    Float,
    /// Sentinel for resolution failure. Sema substitutes this in for
    /// any expression whose type could not be determined (unknown
    /// variable, unknown type annotation, etc.) so that downstream
    /// checks keep running without cascading. Type comparisons treat
    /// `Error` as compatible with anything; see
    /// [`InternPool::is_error`] / [`InternPool::compatible`].
    Error,
    Never,
    /// Anonymous struct (M10): a structural grouping of named
    /// fields. Identity is the ordered (name, type) sequence — no
    /// declared name. Fields and layout read back via
    /// [`InternPool::struct_view`].
    AnonStruct,
    /// Nominal struct (M9). Identity is its declaration ID; layout and
    /// fields are read back via [`InternPool::struct_view`].
    Struct,
    /// Nominal enum (M11). Identity is its declaration ID; variants and
    /// layout are read back via [`InternPool::enum_view`].
    Enum,
    /// Nominal single-variant error with an enum-shaped runtime layout.
    DeclaredError,
    /// Canonical, deduplicated nominal error members.
    ErrorSet,
    /// Concrete enum-shaped `Ok(success)` / `Err(error_set)` union.
    ErrorUnion,
    /// Inference-only union placeholder; never has a runtime layout.
    InferredErrorUnion,
}

/// The CLOSED set of projection kinds (final spec §3.1, D1).
///
/// Never parameterize `View` over an arbitrary type — a
/// `View(TypeId)` meaning "view of any T" would reintroduce the
/// general borrow type Ownership Lite rejects (M8.3): `&int`,
/// `&User` must stay unrepresentable. `Bytes` is inhabited since
/// M8.4.2 (D2); `Slice` still has NO constructor (`Slice` lands with
/// `[T]` arrays in M18).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ViewKind {
    /// `strview` — owner: `str`; element: UTF-8 unit.
    Str,
    /// `bytesview` — owner: `bytes` (`sbytes` is v0.2+); element: `u8` (M20; indexing yields `int` until then). (D2, M8.4.2.)
    Bytes,
    /// `slice[T]` — owners: `[T]` | `list[T]` | `[T; N]`; element: `T`. (M18.)
    Slice(TypeId),
}

/// M9.1 struct attribute flags: the `#[derive(Eq)]` / `#[repr(C)]`
/// bits parsed off the declaration (see `ast::StructAttrs`), recorded
/// on the interned struct so sema's `==` gate (derive_eq) and codegen
/// layout pinning (repr_c) can read them back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StructFlags {
    /// `#[derive(Eq)]` — memberwise `==` / `!=` are synthesized for
    /// the struct and it is Eq-capable.
    pub derive_eq: bool,
    /// `#[repr(C)]` — pin declaration-order field layout. Today the
    /// default algorithm IS declaration order, so this is recorded,
    /// not branched on; it exists so a future reordering optimizer
    /// stays honest.
    pub repr_c: bool,
}

impl StructFlags {
    const BIT_IS_COPY: u32 = 1 << 0;
    const BIT_DERIVE_EQ: u32 = 1 << 1;
    const BIT_REPR_C: u32 = 1 << 2;

    /// Pack into the interned payload's single flags word together
    /// with the `is_copy` bit computed by `define_struct` — the
    /// pre-M9.1 `is_copy` word widened in place, so the payload
    /// gains no words.
    fn pack(self, is_copy: bool) -> u32 {
        let mut bits = 0;
        if is_copy {
            bits |= Self::BIT_IS_COPY;
        }
        if self.derive_eq {
            bits |= Self::BIT_DERIVE_EQ;
        }
        if self.repr_c {
            bits |= Self::BIT_REPR_C;
        }
        bits
    }

    /// Unpack the payload's flags word back into the `is_copy` bit
    /// and the attribute flags.
    fn unpack(word: u32) -> (bool, StructFlags) {
        (
            word & Self::BIT_IS_COPY != 0,
            StructFlags {
                derive_eq: word & Self::BIT_DERIVE_EQ != 0,
                repr_c: word & Self::BIT_REPR_C != 0,
            },
        )
    }
}

/// Read-back view of a defined struct's interned payload (M9) or an
/// anon struct's (M10).
///
/// Returned by value because the payload lives as raw `u32`s in the
/// `extra` arena; consumers are sema, ownership, and codegen layout
/// queries, none of which are hot enough to justify a borrowed
/// decoding view.
#[derive(Clone, Debug)]
pub struct StructView {
    pub name: StringId,
    /// Fields in declaration order; `StructField::idx` equals the
    /// vector position.
    pub fields: Vec<StructField>,
    /// Total size in bytes, including trailing padding to `align`.
    pub size: u32,
    pub align: u32,
    /// True when every field is Copy: the struct duplicates on `=`
    /// and never needs a drop.
    pub is_copy: bool,
    /// M9.1 attribute flags recorded by `define_struct`.
    flags: StructFlags,
}

impl StructView {
    /// `#[derive(Eq)]` was present on the declaration (M9.1): the
    /// struct is Eq-capable and memberwise `==` / `!=` apply.
    pub fn is_eq(&self) -> bool {
        self.flags.derive_eq
    }

    /// `#[repr(C)]` was present on the declaration (M9.1):
    /// declaration-order layout is pinned.
    pub fn is_repr_c(&self) -> bool {
        self.flags.repr_c
    }
}

/// One field of a defined struct.
#[derive(Copy, Clone, Debug)]
pub struct StructField {
    pub name: StringId,
    pub ty: TypeId,
    /// Byte offset from the struct base, natural alignment in
    /// declaration order.
    pub offset: u32,
    /// Declaration-order index (0-based).
    pub idx: u32,
}

/// Payload shape of an enum variant (M11).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum VariantKind {
    /// `Red` — no payload.
    Unit,
    /// `Success(int)` — positional payload; field names are the
    /// synthesized `"0"`, `"1"`, … strings (astgen interns them).
    Tuple,
    /// `Error(code: int)` — named fields, exactly like a struct body.
    Named,
}

impl VariantKind {
    fn to_raw(self) -> u32 {
        self as u32
    }

    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => VariantKind::Unit,
            1 => VariantKind::Tuple,
            2 => VariantKind::Named,
            _ => unreachable!("invalid VariantKind word in enum payload"),
        }
    }
}

/// Input description of one enum variant, passed to
/// [`InternPool::define_enum`]. Tuple-variant fields carry the
/// synthesized names `"0"`, `"1"`, … so all payload handling is uniform.
#[derive(Clone, Debug)]
pub struct EnumVariantDef {
    pub name: StringId,
    pub kind: VariantKind,
    pub fields: Vec<(StringId, TypeId)>,
}

/// Borrowed read-back view of one enum variant (M11). `fields` borrows
/// the pool's `enum_fields` side arena, so decoding allocates nothing.
#[derive(Clone, Debug)]
pub struct EnumVariantView<'a> {
    pub name: StringId,
    pub kind: VariantKind,
    /// Byte offset of the variant's payload from the enum base.
    pub offset: u32,
    /// Payload fields in declaration order, offsets absolute from the
    /// enum base.
    pub fields: &'a [StructField],
}

/// Borrowed read-back view of a defined enum's interned payload (M11),
/// returned by [`InternPool::enum_view`].
pub struct EnumView<'a> {
    pool: &'a InternPool,
    /// Index into `extra` of the layout block.
    start: usize,
}

impl<'a> EnumView<'a> {
    pub fn name(&self) -> StringId {
        StringId::from_raw(self.pool.extra[self.start])
    }

    pub fn size_align(&self) -> (u32, u32) {
        (
            self.pool.extra[self.start + 2],
            self.pool.extra[self.start + 3],
        )
    }

    /// True when every payload field of every variant is Copy.
    pub fn is_copy(&self) -> bool {
        StructFlags::unpack(self.pool.extra[self.start + 4]).0
    }

    /// `#[derive(Eq)]` was present on the declaration (same flag word
    /// as structs; M9.1 semantics apply verbatim to enums).
    pub fn is_eq(&self) -> bool {
        StructFlags::unpack(self.pool.extra[self.start + 4])
            .1
            .derive_eq
    }

    pub fn len(&self) -> usize {
        self.pool.extra[self.start + 1] as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Variants in declaration order.
    pub fn variants(&self) -> impl Iterator<Item = EnumVariantView<'a>> + '_ {
        let pool = self.pool;
        let n = self.len();
        let mut vcur = self.start + 6; // header(5 words) + fields_base(1)
        let mut fcur = pool.extra[self.start + 5] as usize;
        (0..n).map(move |_| {
            let name = StringId::from_raw(pool.extra[vcur]);
            let kind = VariantKind::from_raw(pool.extra[vcur + 1]);
            let offset = pool.extra[vcur + 2];
            let n_fields = pool.extra[vcur + 3] as usize;
            let fields = &pool.enum_fields[fcur..fcur + n_fields];
            // Skip this variant's interleaved `[field_name, field_type]` pairs.
            vcur += 4 + 2 * n_fields;
            fcur += n_fields;
            EnumVariantView {
                name,
                kind,
                offset,
                fields,
            }
        })
    }
}

// ---------- Pool ----------

/// Interned types and strings, modelled on Zig's `InternPool.zig`.
///
/// Both dedup tables are `hashbrown::HashTable<Handle>` rather than
/// `HashMap<Key, Handle>` — they store only the handle (`TypeId` /
/// `StringId`) and recover the key bytes from the arena (`extra`,
/// `string_bytes`) on probe. This lets `intern_str` and
/// `anon_struct` look up by `&str` / `&[(StringId, TypeId)]` without
/// allocating a Vec or String on every call.
#[derive(Debug)]
pub struct InternPool {
    identity: crate::artifact::ArtifactId,
    items: Vec<Item>,
    extra: Vec<u32>,
    /// Dedup for variable-payload types. Stores `TypeId`s; equality
    /// and hash are computed by reading the matching slice out of
    /// `extra` (see `anon_eq` / `anon_hash`).
    type_dedup: HashTable<TypeId>,

    string_bytes: Vec<u8>,
    /// `(offset, len)` into `string_bytes`, indexed by `StringId`.
    strings: Vec<(u32, u32)>,
    /// Dedup for interned strings. Stores `StringId`s; equality and
    /// hash are computed by reading the matching byte range out of
    /// `string_bytes`.
    string_dedup: HashTable<StringId>,
    /// Lazily computed content hash and UTF-8 validity for each `StringId`.
    string_metadata: Vec<std::sync::OnceLock<(u64, bool)>>,

    /// Nominal structs, enums, declared errors, and family aliases keyed by declaration identity.
    nominal_types: std::collections::HashMap<DeclId, TypeId>,
    /// Declaration provenance retained for every nominal type revision, indexed by `TypeId`.
    nominal_declarations: Vec<Option<DeclId>>,

    /// Error-set interning keys include immutable family dependency snapshots.
    error_sets: std::collections::HashMap<errors::ErrorSetKey, TypeId>,
    /// Named family snapshots retained for anonymous and composite sets.
    error_set_families: std::collections::HashMap<TypeId, Vec<errors::ErrorFamilyDependency>>,
    error_unions: std::collections::HashMap<(TypeId, TypeId), TypeId>,
    inferred_error_unions: std::collections::HashMap<TypeId, TypeId>,

    /// Decoded enum-shaped payload fields, appended per variant in
    /// declaration order; `enum_view` borrows slices of this arena.
    enum_fields: Vec<StructField>,

    /// Single shared `BuildHasher` so probe-time and resize-time
    /// hashes match. `DefaultHashBuilder` is hashbrown's default
    /// (foldhash); fine for a compiler with no DoS surface.
    hasher: DefaultHashBuilder,
}

fn hash_bytes(hasher: &DefaultHashBuilder, bytes: &[u8]) -> u64 {
    hasher.hash_one(bytes)
}

fn hash_anon_fields(hasher: &DefaultHashBuilder, fields: &[(StringId, TypeId)]) -> u64 {
    // Hash the name/type pair sequence directly so the same hash is
    // reachable from a `&[(StringId, TypeId)]` query and from
    // rehashing a payload read out of `extra` during table resize
    // (see `anon_hash`).
    let mut h = hasher.build_hasher();
    for &(name, ty) in fields {
        h.write_u32(name.raw());
        h.write_u32(ty.raw());
    }
    h.finish()
}

/// Read an anon struct's per-field words out of `extra`: 3 words
/// (`field_name`, `field_type`, `offset`) per field, in written
/// order.
///
/// Returns `None` if `id` does not point at a `Tag::AnonStruct` item;
/// callers in the dedup-probe path use `None` as "not equal".
fn anon_extra_slice<'a>(items: &[Item], extra: &'a [u32], id: TypeId) -> Option<&'a [u32]> {
    let item = items[id.0 as usize];
    if !matches!(item.tag, Tag::AnonStruct) {
        return None;
    }
    let start = item.data as usize;
    let n = extra[start + 1] as usize;
    Some(&extra[start + 5..start + 5 + 3 * n])
}

fn anon_eq(items: &[Item], extra: &[u32], candidate: TypeId, query: &[(StringId, TypeId)]) -> bool {
    let Some(stored) = anon_extra_slice(items, extra, candidate) else {
        return false;
    };
    if stored.len() != query.len() * 3 {
        return false;
    }
    // Offsets are layout-derived from the ordered (name, type) pairs,
    // so comparing name and type per field fully determines identity.
    stored
        .as_chunks::<3>()
        .0
        .iter()
        .zip(query)
        .all(|(w, &(qname, qty))| w[0] == qname.raw() && w[1] == qty.raw())
}

fn anon_hash(items: &[Item], extra: &[u32], hasher: &DefaultHashBuilder, candidate: TypeId) -> u64 {
    let stored =
        anon_extra_slice(items, extra, candidate).expect("non-anon struct in anon dedup table");
    let mut h = hasher.build_hasher();
    for w in stored.as_chunks::<3>().0 {
        h.write_u32(w[0]);
        h.write_u32(w[1]);
    }
    h.finish()
}

fn str_bytes<'a>(strings: &[(u32, u32)], string_bytes: &'a [u8], id: StringId) -> &'a [u8] {
    let (offset, len) = strings[id.0 as usize];
    &string_bytes[offset as usize..(offset + len) as usize]
}

fn str_eq(strings: &[(u32, u32)], string_bytes: &[u8], candidate: StringId, query: &[u8]) -> bool {
    str_bytes(strings, string_bytes, candidate) == query
}

fn str_hash(
    strings: &[(u32, u32)],
    string_bytes: &[u8],
    hasher: &DefaultHashBuilder,
    candidate: StringId,
) -> u64 {
    hash_bytes(hasher, str_bytes(strings, string_bytes, candidate))
}

#[cfg(test)]
thread_local! {
    static COMPATIBLE_PAIR_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_compatible_pair_visits() {
    COMPATIBLE_PAIR_VISITS.with(|visits| visits.set(0));
}

#[cfg(test)]
fn compatible_pair_visits() -> usize {
    COMPATIBLE_PAIR_VISITS.with(|visits| visits.get())
}

impl InternPool {
    /// Identity of the interned type and layout context.
    pub fn identity(&self) -> crate::artifact::ArtifactId {
        self.identity
    }

    pub fn nominal_type(&self, decl: DeclId) -> Option<TypeId> {
        self.nominal_types.get(&decl).copied()
    }

    fn record_nominal_declaration(&mut self, ty: TypeId, decl: DeclId) {
        let index = ty.raw() as usize;
        if self.nominal_declarations.len() <= index {
            self.nominal_declarations.resize(index + 1, None);
        }
        self.nominal_declarations[index] = Some(decl);
    }

    /// Reverse nominal lookup, including historical layout revisions.
    pub fn nominal_declaration(&self, ty: TypeId) -> Option<DeclId> {
        self.nominal_declarations
            .get(ty.raw() as usize)
            .copied()
            .flatten()
    }

    pub fn new() -> Self {
        let mut pool = Self {
            identity: crate::artifact::ArtifactId::fresh(),
            items: Vec::with_capacity(10),
            extra: Vec::new(),
            type_dedup: HashTable::new(),
            string_bytes: Vec::new(),
            strings: Vec::new(),
            string_dedup: HashTable::new(),
            string_metadata: Vec::new(),
            nominal_types: std::collections::HashMap::new(),
            nominal_declarations: Vec::new(),
            error_sets: std::collections::HashMap::new(),
            error_set_families: std::collections::HashMap::new(),
            error_unions: std::collections::HashMap::new(),
            inferred_error_unions: std::collections::HashMap::new(),
            enum_fields: Vec::new(),
            hasher: DefaultHashBuilder::default(),
        };
        // Order matters: must match ID_VOID..ID_ERROR.
        pool.items.push(Item {
            tag: Tag::Void,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::Bool,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::Int,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::Str,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::Float,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::Error,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::Never,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::View,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::Bytes,
            data: 0,
        });
        pool.items.push(Item {
            tag: Tag::View,
            data: 1,
        });
        debug_assert!(pool.items.len() == (ID_BYTESVIEW + 1) as usize);

        // Well-known attribute vocabulary (M9.1) at fixed string ids
        // (see `StringId::ATTR_*`): interned before any user string so
        // the pool-less parser can recognize the attribute names by
        // identity. Order defines the ids.
        debug_assert_eq!(
            pool.strings.len(),
            0,
            "user strings must come after the well-known ids"
        );
        let _ = pool.intern_str("derive");
        let _ = pool.intern_str("Eq");
        let _ = pool.intern_str("repr");
        let _ = pool.intern_str("C");
        pool
    }

    // ----- Type accessors -----

    pub fn checked_kind(&self, id: TypeId) -> Option<TypeKind> {
        let item = self.items.get(id.0 as usize)?;
        Some(match item.tag {
            Tag::Void => TypeKind::Void,
            Tag::Bool => TypeKind::Bool,
            Tag::Int => TypeKind::Int,
            Tag::Str => TypeKind::Str,
            Tag::Bytes => TypeKind::Bytes,
            Tag::Float => TypeKind::Float,
            Tag::Error => TypeKind::Error,
            Tag::Never => TypeKind::Never,
            Tag::View => match item.data {
                0 => TypeKind::View(ViewKind::Str),
                1 => TypeKind::View(ViewKind::Bytes),
                // Trusted-producer invariant: no Slice constructor
                // exists until M18, so the pool can never hold a
                // `data >= 2` payload.
                _ => unreachable!("no Slice constructor exists"),
            },
            Tag::AnonStruct => TypeKind::AnonStruct,
            Tag::Struct => TypeKind::Struct,
            Tag::Enum => TypeKind::Enum,
            Tag::DeclaredError => TypeKind::DeclaredError,
            Tag::ErrorSet => TypeKind::ErrorSet,
            Tag::ErrorUnion => TypeKind::ErrorUnion,
            Tag::InferredErrorUnion => TypeKind::InferredErrorUnion,
        })
    }

    pub fn kind(&self, id: TypeId) -> TypeKind {
        self.checked_kind(id).expect("type ID out of range")
    }

    pub const fn void(&self) -> TypeId {
        TypeId(ID_VOID)
    }
    pub const fn bool_(&self) -> TypeId {
        TypeId(ID_BOOL)
    }
    pub const fn int(&self) -> TypeId {
        TypeId(ID_INT)
    }
    pub const fn str_(&self) -> TypeId {
        TypeId(ID_STR)
    }
    pub const fn str_view(&self) -> TypeId {
        TypeId(ID_STRVIEW)
    }
    pub const fn bytes(&self) -> TypeId {
        TypeId(ID_BYTES)
    }
    pub const fn bytes_view(&self) -> TypeId {
        TypeId(ID_BYTESVIEW)
    }
    pub const fn float(&self) -> TypeId {
        TypeId(ID_FLOAT)
    }
    pub const fn error_type(&self) -> TypeId {
        TypeId(ID_ERROR)
    }

    pub const fn never(&self) -> TypeId {
        TypeId(ID_NEVER)
    }

    pub fn is_error(&self, id: TypeId) -> bool {
        id.0 == ID_ERROR
    }

    pub fn is_never(&self, id: TypeId) -> bool {
        id.0 == ID_NEVER
    }

    /// True for types whose values are duplicated on `=` without
    /// invalidating the source. Mirrors Mojo's `Copyable` trait for
    /// the scalar primitives: `int`, `float`, `bool`, plus the
    /// non-owning views (`strview`, M8.4; `bytesview`, M8.4.2) —
    /// copying a view aliases the buffer but owns nothing. A struct
    /// (M9 nominal / M10 anon) is Copy when every field is (flag
    /// computed by `define_struct` / `anon_struct`). Used by sema (to
    /// flag redundant `move` annotations) and by the ownership pass
    /// (to short-circuit liveness on these values — they never
    /// enter the lattice).
    pub fn is_copy(&self, ty: TypeId) -> bool {
        match self.kind(ty) {
            TypeKind::Int | TypeKind::Float | TypeKind::Bool | TypeKind::View(_) => true,
            // Struct or anon struct: the flag computed at
            // define/intern time. A declared-but-undefined struct
            // panics in `struct_view` (trusted-producer contract:
            // define before querying).
            TypeKind::Struct | TypeKind::AnonStruct => self.struct_view(ty).is_copy,
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => self.enum_view(ty).is_copy(),
            _ => false,
        }
    }

    /// True for types usable as a `#[derive(Eq)]` struct field (M9.1):
    /// the scalar primitives (`int`, `float`, `bool`, `str`, `bytes`)
    /// and any struct that declared its own `#[derive(Eq)]`.
    /// Everything else — `void`, `never`, views — is not Eq-capable.
    /// An anon struct (M10) carries no attributes; it is Eq-capable
    /// exactly when every field is, computed recursively.
    pub fn is_eq_capable(&self, ty: TypeId) -> bool {
        match self.kind(ty) {
            TypeKind::Int | TypeKind::Float | TypeKind::Bool | TypeKind::Str | TypeKind::Bytes => {
                true
            }
            // Defined struct: the `derive_eq` flag recorded by
            // `define_struct`. Same trusted-producer contract as
            // `is_copy` — define before querying.
            TypeKind::Struct => self.struct_view(ty).is_eq(),
            // Enums (M11): the same flag recorded by `define_enum`;
            // sema gates the derive like it does for structs.
            TypeKind::Enum => self.enum_view(ty).is_eq(),
            TypeKind::AnonStruct => self
                .struct_view(ty)
                .fields
                .iter()
                .all(|f| self.is_eq_capable(f.ty)),
            _ => false,
        }
    }

    /// True for all projection types (final spec §3.1). The dominant
    /// query — P2 freeze, E1–E4, implicit conversion are kind-agnostic.
    pub fn is_view(&self, t: TypeId) -> bool {
        matches!(self.kind(t), TypeKind::View(_))
    }

    /// Element type of a view (`T` for `slice[T]`; the UTF-8 code unit for
    /// `strview`).
    ///
    /// At M8.4 the pool has no char/u8 primitive, so the `strview`
    /// element type is not representable and this returns `None` for
    /// `View(Str)`; `Some(elem)` only decodes for `View(Slice(elem))`
    /// (uninhabited until M18). Callers needing UTF-8 semantics
    /// sub-match `ViewKind::Str` directly instead.
    pub fn view_elem(&self, t: TypeId) -> Option<TypeId> {
        match self.kind(t) {
            TypeKind::View(ViewKind::Str) => None,
            // `bytesview`'s element type is `u8`, which does not exist
            // until M20 — not representable until then.
            TypeKind::View(ViewKind::Bytes) => None,
            TypeKind::View(ViewKind::Slice(elem)) => Some(elem),
            _ => None,
        }
    }

    /// Implicit view conversion table (§3.4): owner → view. Lookup, not
    /// scattered conditionals. `str → strview` (M8.4), `bytes → bytesview`
    /// (M8.4.2).
    pub fn owner_view(&self, owner: TypeId) -> Option<TypeId> {
        if owner == self.str_() {
            Some(self.str_view())
        } else if owner == self.bytes() {
            Some(self.bytes_view())
        } else {
            None
        }
    }

    /// Inverse of [`InternPool::owner_view`]: view → owner. Drives the
    /// P6' re-borrow (view passed to an owned borrow parameter).
    pub fn view_owner(&self, view: TypeId) -> Option<TypeId> {
        if view == self.str_view() {
            Some(self.str_())
        } else if view == self.bytes_view() {
            Some(self.bytes())
        } else {
            None
        }
    }

    /// Compatibility predicate that absorbs the `Error` sentinel and compares
    /// error sets and unions by their resolved members.
    /// Used anywhere sema would otherwise emit a type-mismatch.
    pub fn compatible(&self, a: TypeId, b: TypeId) -> bool {
        if a == b || self.is_error(a) || self.is_error(b) || self.is_never(a) || self.is_never(b) {
            return true;
        }
        let mut pending = vec![(a, b)];
        let mut visited = std::collections::HashSet::new();
        while let Some((a, b)) = pending.pop() {
            if !visited.insert((a, b)) {
                continue;
            }
            #[cfg(test)]
            COMPATIBLE_PAIR_VISITS.with(|visits| visits.set(visits.get() + 1));
            if a == b
                || self.is_error(a)
                || self.is_error(b)
                || self.is_never(a)
                || self.is_never(b)
            {
                continue;
            }
            match (self.kind(a), self.kind(b)) {
                (
                    TypeKind::DeclaredError | TypeKind::ErrorSet,
                    TypeKind::DeclaredError | TypeKind::ErrorSet,
                ) => {
                    if self.error_set_view(a).members != self.error_set_view(b).members {
                        return false;
                    }
                }
                (TypeKind::ErrorUnion, TypeKind::ErrorUnion) => {
                    let a = self.error_union_view(a);
                    let b = self.error_union_view(b);
                    pending.push((a.error_set, b.error_set));
                    pending.push((a.success, b.success));
                }
                (TypeKind::AnonStruct, TypeKind::AnonStruct) => {
                    let a = self.struct_view(a);
                    let b = self.struct_view(b);
                    if a.fields.len() != b.fields.len()
                        || a.fields
                            .iter()
                            .zip(&b.fields)
                            .any(|(a, b)| a.name != b.name)
                    {
                        return false;
                    }
                    pending.extend(a.fields.iter().zip(&b.fields).map(|(a, b)| (a.ty, b.ty)));
                }
                _ => return false,
            }
        }
        true
    }

    /// Intern an anonymous struct type (M10): a structural grouping
    /// of named fields with no declared identity. Dedups on the
    /// ordered (name, type) pairs with no per-call key allocation:
    /// the probe hashes `fields` directly and compares it against
    /// each candidate's field words in `extra`.
    ///
    /// Single-phase, unlike nominal structs: layout, the Copy flag,
    /// and the interned-`""` sentinel name are all computed here,
    /// because a structural type cannot be referenced before every
    /// field type is fully interned. The payload is the exact layout
    /// `define_struct` writes (with default flags), so `struct_view`
    /// reads anon structs back without knowing which tag produced
    /// them.
    pub fn anon_struct(&mut self, fields: &[(StringId, TypeId)]) -> TypeId {
        let hash = hash_anon_fields(&self.hasher, fields);

        // Probe path: fully immutable. Borrow `items` and `extra`
        // through `self` for the closure.
        let items = &self.items;
        let extra = &self.extra;
        if let Some(&id) = self
            .type_dedup
            .find(hash, |&candidate| anon_eq(items, extra, candidate, fields))
        {
            return id;
        }

        // Insert path: written-order layout and Copy inference,
        // exactly as `define_struct` computes them.
        let mut offset = 0u32;
        let mut align = 1u32;
        let mut offsets = Vec::with_capacity(fields.len());
        let mut is_copy = true;
        for &(_, fty) in fields {
            let (fsize, falign) = self.size_align(fty);
            if falign != 0 {
                offset = offset.next_multiple_of(falign);
            }
            offsets.push(offset);
            offset = offset
                .checked_add(fsize)
                .expect("struct layout overflow: size exceeds u32::MAX");
            align = align.max(falign);
            is_copy &= self.is_copy(fty);
        }
        let size = offset.next_multiple_of(align);
        let name = self.intern_str("");
        let data = u32::try_from(self.extra.len())
            .expect("extra arena overflow: more than u32::MAX u32 entries");
        let n_fields = u32::try_from(fields.len())
            .expect("struct field count overflow: more than u32::MAX fields");
        self.extra.push(name.raw());
        self.extra.push(n_fields);
        self.extra.push(size);
        self.extra.push(align);
        self.extra.push(StructFlags::default().pack(is_copy));
        for (field_offset, &(fname, fty)) in offsets.iter().zip(fields) {
            self.extra.push(fname.raw());
            self.extra.push(fty.raw());
            self.extra.push(*field_offset);
        }
        let id = TypeId(
            u32::try_from(self.items.len())
                .expect("type pool overflow: more than u32::MAX types interned"),
        );
        self.items.push(Item {
            tag: Tag::AnonStruct,
            data,
        });

        // Disjoint-field reborrows so the resize-time hasher
        // closure can read `items`/`extra` while `type_dedup` is
        // mutably borrowed.
        let items = &self.items;
        let extra = &self.extra;
        let hasher = &self.hasher;
        self.type_dedup.insert_unique(hash, id, |&candidate| {
            anon_hash(items, extra, hasher, candidate)
        });
        id
    }

    // ----- Structs (M9) -----

    /// Reserve a struct identity. Redeclaration reuses the current `TypeId`, including the latest layout revision, without allocating a new one.
    ///
    /// The item is pushed with `data == u32::MAX` (declared, not yet
    /// defined) so that self-references and cycles can be *detected*
    /// by the producer before layout is computed. `define_struct`
    /// fills the payload once all field types are fully defined.
    pub fn declare_struct(&mut self, decl: DeclId, _name: StringId) -> TypeId {
        if let Some(&id) = self.nominal_types.get(&decl) {
            assert!(
                matches!(self.items[id.0 as usize].tag, Tag::Struct),
                "nominal declaration kind changed"
            );
            return id;
        }
        let id = TypeId(
            u32::try_from(self.items.len())
                .expect("type pool overflow: more than u32::MAX types interned"),
        );
        self.items.push(Item {
            tag: Tag::Struct,
            data: u32::MAX,
        });
        self.record_nominal_declaration(id, decl);
        self.nominal_types.insert(decl, id);
        id
    }

    /// True once `define_struct` has filled the payload.
    pub fn is_defined_struct(&self, id: TypeId) -> bool {
        matches!(
            self.items.get(id.0 as usize),
            Some(Item {
                tag: Tag::Struct,
                data
            }) if *data != u32::MAX
        )
    }

    pub fn is_defined_nominal(&self, id: TypeId) -> bool {
        match self.items.get(id.0 as usize) {
            Some(Item {
                tag: Tag::Struct | Tag::Enum | Tag::DeclaredError,
                data,
            }) => *data != u32::MAX,
            Some(Item {
                tag: Tag::ErrorSet,
                data,
            }) => *data != u32::MAX && self.nominal_declaration(id).is_some(),
            _ => false,
        }
    }

    fn fresh_nominal_type(&mut self, id: TypeId) -> TypeId {
        let item = self.items[id.0 as usize];
        let decl = self
            .nominal_declaration(id)
            .expect("nominal layout revision requires the declaration's current type");
        assert_eq!(
            self.nominal_type(decl),
            Some(id),
            "nominal layout revision requires the declaration's current type"
        );
        let fresh = TypeId(
            u32::try_from(self.items.len())
                .expect("type pool overflow: more than u32::MAX types interned"),
        );
        self.items.push(Item {
            tag: item.tag,
            data: u32::MAX,
        });
        self.record_nominal_declaration(fresh, decl);
        fresh
    }

    fn publish_nominal_type(&mut self, id: TypeId) {
        let decl = self
            .nominal_declaration(id)
            .expect("nominal layout publication requires a declaration");
        debug_assert!(self.is_defined_nominal(id));
        let previous = self.nominal_types.insert(decl, id);
        debug_assert!(previous.is_some());
    }

    /// Install or revise a declared struct's field list, computed layout
    /// (offsets, size, align), inferred Copy flag, and attribute flags.
    /// Equal metadata replays to `id`; changed metadata preserves `id`
    /// and returns a fresh current type for the same declaration.
    /// Changed metadata requires `id` to be current. After a revision,
    /// use the returned ID or `nominal_type` before another change;
    /// exact replay of an older ID is still accepted.
    ///
    /// Layout is declaration order with natural alignment, computed
    /// here so sema, ownership, and codegen all read it from the pool.
    /// `repr_c` in `flags` is recorded, not branched on: the default
    /// layout computes identically. Every field type must be fully
    /// defined before the call — the producer's DFS guarantees that or
    /// errors first.
    ///
    /// Extra block at `data`:
    /// `[name, n_fields, size, align, flags]` then per field
    /// `[field_name, field_type, offset]` (3 words each). The `flags`
    /// word packs `is_copy` (bit 0), `derive_eq` (bit 1), and
    /// `repr_c` (bit 2).
    pub fn define_struct(
        &mut self,
        id: TypeId,
        name: StringId,
        fields: &[(StringId, TypeId)],
        flags: StructFlags,
    ) -> TypeId {
        debug_assert!(matches!(self.items[id.0 as usize].tag, Tag::Struct));
        let id = if self.is_defined_struct(id) {
            let current = self.struct_view(id);
            if current.name == name
                && current.flags == flags
                && current
                    .fields
                    .iter()
                    .map(|field| (field.name, field.ty))
                    .eq(fields.iter().copied())
            {
                return id;
            }
            self.fresh_nominal_type(id)
        } else {
            id
        };
        let mut offset = 0u32;
        let mut align = 1u32;
        let mut offsets = Vec::with_capacity(fields.len());
        let mut is_copy = true;
        for &(_, fty) in fields {
            let (fsize, falign) = self.size_align(fty);
            if falign != 0 {
                offset = offset.next_multiple_of(falign);
            }
            offsets.push(offset);
            offset = offset
                .checked_add(fsize)
                .expect("struct layout overflow: size exceeds u32::MAX");
            align = align.max(falign);
            is_copy &= self.is_copy(fty);
        }
        let size = offset.next_multiple_of(align);
        let data = u32::try_from(self.extra.len())
            .expect("extra arena overflow: more than u32::MAX u32 entries");
        let n_fields = u32::try_from(fields.len())
            .expect("struct field count overflow: more than u32::MAX fields");
        self.extra.push(name.raw());
        self.extra.push(n_fields);
        self.extra.push(size);
        self.extra.push(align);
        self.extra.push(flags.pack(is_copy));
        for (field_offset, &(fname, fty)) in offsets.iter().zip(fields) {
            self.extra.push(fname.raw());
            self.extra.push(fty.raw());
            self.extra.push(*field_offset);
        }
        self.items[id.0 as usize].data = data;
        self.publish_nominal_type(id);
        id
    }

    /// Read back a defined struct's payload (or an anon struct's,
    /// single-phase-interned).
    ///
    /// Trusted-producer contract: callers must define the struct (or
    /// observe that `anon_struct` interned it whole) before querying.
    /// A declared-but-undefined struct trips the `debug_assert!`
    /// below; in release the `extra` index (`u32::MAX`) is out of
    /// bounds and still panics — it can never silently decode
    /// garbage.
    pub fn struct_view(&self, id: TypeId) -> StructView {
        let item = self.items[id.0 as usize];
        debug_assert!(matches!(item.tag, Tag::Struct | Tag::AnonStruct));
        debug_assert!(
            item.data != u32::MAX,
            "struct_view on declared-but-undefined struct"
        );
        let start = item.data as usize;
        let n = self.extra[start + 1] as usize;
        let mut fields = Vec::with_capacity(n);
        for i in 0..n {
            let base = start + 5 + 3 * i;
            fields.push(StructField {
                name: StringId::from_raw(self.extra[base]),
                ty: TypeId::from_raw(self.extra[base + 1]),
                offset: self.extra[base + 2],
                idx: u32::try_from(i).expect("struct field index overflow"),
            });
        }
        let (is_copy, flags) = StructFlags::unpack(self.extra[start + 4]);
        StructView {
            name: StringId::from_raw(self.extra[start]),
            fields,
            size: self.extra[start + 2],
            align: self.extra[start + 3],
            is_copy,
            flags,
        }
    }

    /// Field lookup by name, for sema.
    pub fn struct_field(&self, id: TypeId, field: StringId) -> Option<StructField> {
        self.struct_view(id)
            .fields
            .into_iter()
            .find(|f| f.name == field)
    }

    // ----- Enums (M11) -----

    /// Reserve an enum identity. Redeclaration reuses the current `TypeId`, including the latest layout revision, without allocating a new one.
    /// The two-phase representation matches [`InternPool::declare_struct`]:
    /// `data == u32::MAX` until `define_enum` fills the payload.
    pub fn declare_enum(&mut self, decl: DeclId, _name: StringId) -> TypeId {
        if let Some(&id) = self.nominal_types.get(&decl) {
            assert!(
                matches!(self.items[id.0 as usize].tag, Tag::Enum),
                "nominal declaration kind changed"
            );
            return id;
        }
        let id = TypeId(
            u32::try_from(self.items.len())
                .expect("type pool overflow: more than u32::MAX types interned"),
        );
        self.items.push(Item {
            tag: Tag::Enum,
            data: u32::MAX,
        });
        self.record_nominal_declaration(id, decl);
        self.nominal_types.insert(decl, id);
        id
    }

    /// Fill a declared enum's payload: variant directory, computed
    /// layout, and the inferred Copy flag. Layout (M11 spec §2): `i32`
    /// tag at offset 0; each variant's payload is a struct layout
    /// placed at `align_up(4, payload_align)` — natural alignment, with
    /// no small-payload packing exception; `size = align_up(end_of_
    /// largest_payload, max(4, max_variant_align))`. Offsets are
    /// absolute; payload types must be fully defined first.
    ///
    /// Extra block at `data`: `[name, n_variants, size, align, flags,
    /// fields_base]`, then per variant `[name, kind, offset, n_fields]`
    /// then per field `[field_name, field_type]`. `flags` is
    /// `flags.pack(is_copy)` — `define_struct`'s word verbatim, so
    /// `#[derive(Eq)]` rides bit 1. `fields_base` indexes the
    /// `enum_fields` side arena, which holds the full `StructField`
    /// records so `enum_view` borrows slices, never a per-decode `Vec`.
    ///
    /// Trusted-producer contract: panics on zero variants or duplicate
    /// variant names (Sema pre-validates both). Equal metadata replays
    /// to `id`; changed metadata preserves `id` and returns a fresh
    /// current type for the same declaration. Changed metadata requires
    /// `id` to be current; use the returned ID or `nominal_type` before
    /// another revision. Exact replay of an older ID is accepted.
    pub fn define_enum(
        &mut self,
        id: TypeId,
        name: StringId,
        variants: &[EnumVariantDef],
        flags: StructFlags,
    ) -> TypeId {
        debug_assert!(matches!(self.items[id.0 as usize].tag, Tag::Enum));
        self.define_enum_layout(id, name, variants, flags, false)
    }

    fn define_enum_layout(
        &mut self,
        id: TypeId,
        name: StringId,
        variants: &[EnumVariantDef],
        flags: StructFlags,
        allow_duplicate_variants: bool,
    ) -> TypeId {
        assert!(!variants.is_empty(), "enum needs at least one variant");
        if !allow_duplicate_variants {
            let mut seen = std::collections::HashSet::with_capacity(variants.len());
            for v in variants {
                assert!(seen.insert(v.name), "duplicate variant name");
            }
        }
        let id = if self.is_defined_nominal(id) {
            let current = self.enum_view(id);
            let current_flags = StructFlags::unpack(current.pool.extra[current.start + 4]).1;
            if current.name() == name
                && current_flags == flags
                && current.len() == variants.len()
                && current.variants().zip(variants).all(|(current, variant)| {
                    current.name == variant.name
                        && current.kind == variant.kind
                        && current
                            .fields
                            .iter()
                            .map(|field| (field.name, field.ty))
                            .eq(variant.fields.iter().copied())
                })
            {
                return id;
            }
            self.fresh_nominal_type(id)
        } else {
            id
        };
        let item = self.items[id.0 as usize];
        assert!(item.data == u32::MAX, "enum layout already defined");

        // Pass 1: per-variant payload layout (struct rules) plus the enum-wide accumulation.
        let mut end = ENUM_TAG_SIZE; // end of the largest payload
        let mut max_align = ENUM_TAG_SIZE; // enum align >= tag align
        let mut is_copy = true;
        let mut offsets = Vec::with_capacity(variants.len());
        let mut field_offsets = Vec::with_capacity(variants.len());
        for v in variants {
            let mut payload_end = 0u32;
            let mut payload_align = 1u32;
            let mut rel_offsets = Vec::with_capacity(v.fields.len());
            for &(_, fty) in &v.fields {
                let (fsize, falign) = self.size_align(fty);
                if falign != 0 {
                    payload_end = payload_end.next_multiple_of(falign);
                }
                rel_offsets.push(payload_end);
                payload_end = payload_end
                    .checked_add(fsize)
                    .expect("enum payload layout overflow: size exceeds u32::MAX");
                payload_align = payload_align.max(falign);
                is_copy &= self.is_copy(fty);
            }
            let payload_size = payload_end.next_multiple_of(payload_align);
            // Every payload sits at its naturally-aligned offset right
            // after the tag: align_up(tag size, payload align).
            let offset = ENUM_TAG_SIZE.next_multiple_of(payload_align);
            let vend = offset
                .checked_add(payload_size)
                .expect("enum layout overflow");
            end = end.max(vend);
            max_align = max_align.max(payload_align);
            offsets.push(offset);
            field_offsets.push(rel_offsets);
        }
        let size = end.next_multiple_of(max_align);

        // Pass 2: header + directory in `extra`, full field records in the side arena.
        let data = u32::try_from(self.extra.len())
            .expect("extra arena overflow: more than u32::MAX u32 entries");
        let fields_base = u32::try_from(self.enum_fields.len()).expect("enum fields overflow");
        self.extra.extend_from_slice(&[
            name.raw(),
            u32::try_from(variants.len()).expect("enum variant count overflow"),
            size,
            max_align,
            flags.pack(is_copy),
            fields_base,
        ]);
        for ((v, offset), rel_offsets) in variants.iter().zip(&offsets).zip(&field_offsets) {
            let n_fields = u32::try_from(v.fields.len()).expect("enum field count overflow");
            self.extra
                .extend_from_slice(&[v.name.raw(), v.kind.to_raw(), *offset, n_fields]);
            for (idx, ((fname, fty), rel)) in v.fields.iter().zip(rel_offsets).enumerate() {
                self.extra.extend_from_slice(&[fname.raw(), fty.raw()]);
                self.enum_fields.push(StructField {
                    name: *fname,
                    ty: *fty,
                    offset: *offset + rel,
                    idx: u32::try_from(idx).expect("enum payload field index overflow"),
                });
            }
        }
        self.items[id.0 as usize].data = data;
        if matches!(item.tag, Tag::Enum | Tag::DeclaredError) {
            self.publish_nominal_type(id);
        }
        id
    }

    /// Read back a defined enum-shaped payload. Same trusted-producer
    /// contract as `struct_view`: define before querying. Inference-only
    /// error unions deliberately have no enum view.
    pub fn enum_view(&self, id: TypeId) -> EnumView<'_> {
        let item = self.items[id.0 as usize];
        debug_assert!(matches!(
            item.tag,
            Tag::Enum | Tag::DeclaredError | Tag::ErrorSet | Tag::ErrorUnion
        ));
        debug_assert!(item.data != u32::MAX, "enum_view on undefined type");
        EnumView {
            pool: self,
            start: item.data as usize,
        }
    }

    /// `(size, align)` in bytes for types with a fixed layout:
    /// void (0,1); bool (1,1); int/float (8,8); str/bytes (24,8);
    /// view (16,8); structs and all runtime enum-shaped types use their
    /// stored layout. The empty error set is uniquely (0,0).
    pub fn size_align(&self, ty: TypeId) -> (u32, u32) {
        match self.kind(ty) {
            TypeKind::Void => (0, 1),
            TypeKind::Bool => (1, 1),
            TypeKind::Int | TypeKind::Float => (8, 8),
            TypeKind::Str | TypeKind::Bytes => (24, 8),
            TypeKind::View(_) => (16, 8),
            TypeKind::Struct | TypeKind::AnonStruct => {
                let v = self.struct_view(ty);
                (v.size, v.align)
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => self.enum_view(ty).size_align(),
            other => unreachable!("size_align: no layout for {other:?}"),
        }
    }

    /// True for types that own heap state and must be dropped:
    /// `str`/`bytes`, a struct that is not Copy, or an enum-shaped type
    /// with any needs-drop field in any variant.
    pub fn needs_drop(&self, ty: TypeId) -> bool {
        match self.kind(ty) {
            TypeKind::Str | TypeKind::Bytes => true,
            TypeKind::Struct | TypeKind::AnonStruct => !self.struct_view(ty).is_copy,
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => self
                .enum_view(ty)
                .variants()
                .any(|v| v.fields.iter().any(|f| self.needs_drop(f.ty))),
            _ => false,
        }
    }

    // ----- String interning -----

    /// Number of interned strings; also the exclusive upper bound of
    /// valid `StringId::raw()` values, so read-only consumers (e.g.
    /// codegen) can size dense `StringId`-indexed side tables from it.
    pub fn string_count(&self) -> usize {
        self.strings.len()
    }

    pub(crate) fn string_hash(&self, id: StringId) -> u64 {
        self.string_metadata[id.0 as usize]
            .get_or_init(|| {
                let mut hasher = crate::artifact::StampHasher::default();
                hasher.write(self.bytes_payload(id));
                (
                    hasher.finish(),
                    std::str::from_utf8(self.bytes_payload(id)).is_ok(),
                )
            })
            .0
    }

    pub(crate) fn string_is_utf8(&self, id: StringId) -> bool {
        self.string_metadata[id.0 as usize]
            .get_or_init(|| {
                let mut hasher = crate::artifact::StampHasher::default();
                hasher.write(self.bytes_payload(id));
                (
                    hasher.finish(),
                    std::str::from_utf8(self.bytes_payload(id)).is_ok(),
                )
            })
            .1
    }

    /// Look up an already-interned string without inserting.
    ///
    /// Returns `None` if `s` has never been passed to `intern_str`.
    /// Useful for read-only consumers (e.g. codegen) that need to
    /// resolve a known name like `"main"` against the pool without
    /// taking `&mut`.
    pub fn find_str(&self, s: &str) -> Option<StringId> {
        let hash = hash_bytes(&self.hasher, s.as_bytes());
        self.string_dedup
            .find(hash, |&candidate| {
                str_eq(&self.strings, &self.string_bytes, candidate, s.as_bytes())
            })
            .copied()
    }

    pub fn intern_str(&mut self, s: &str) -> StringId {
        self.intern_bytes(s.as_bytes())
    }

    /// Intern raw bytes (M8.4.2): `b"..."` literal payloads are not
    /// necessarily valid UTF-8. Shares the string arena and dedup table
    /// with `intern_str` — same bytes, same `StringId`. Ids interned
    /// here must be read back through [`InternPool::bytes_payload`];
    /// calling `str()` on one is only sound when the bytes are valid
    /// UTF-8.
    pub fn intern_bytes(&mut self, s: &[u8]) -> StringId {
        let hash = hash_bytes(&self.hasher, s);

        // Probe path: hash `s` directly and compare against each
        // candidate's bytes in `string_bytes`. No allocation.
        let strings = &self.strings;
        let string_bytes = &self.string_bytes;
        if let Some(&id) = self.string_dedup.find(hash, |&candidate| {
            str_eq(strings, string_bytes, candidate, s)
        }) {
            return id;
        }

        // Insert path.
        let offset = u32::try_from(self.string_bytes.len())
            .expect("string arena overflow: more than u32::MAX bytes");
        let len = u32::try_from(s.len()).expect("string too large: more than u32::MAX bytes");
        self.string_bytes.extend_from_slice(s);
        let id = StringId(
            u32::try_from(self.strings.len())
                .expect("string table overflow: more than u32::MAX strings interned"),
        );
        self.strings.push((offset, len));
        self.string_metadata.push(std::sync::OnceLock::new());

        let strings = &self.strings;
        let string_bytes = &self.string_bytes;
        let hasher = &self.hasher;
        self.string_dedup.insert_unique(hash, id, |&candidate| {
            str_hash(strings, string_bytes, hasher, candidate)
        });
        id
    }

    /// Raw bytes behind a `StringId` (M8.4.2). Unlike
    /// [`InternPool::str`] this makes no UTF-8 assumption — the only
    /// correct reader for `intern_bytes` payloads. (Named
    /// `bytes_payload`, not `bytes`: `bytes()` is the `TypeId`
    /// accessor and Rust has no overloading.)
    pub fn bytes_payload(&self, id: StringId) -> &[u8] {
        str_bytes(&self.strings, &self.string_bytes, id)
    }

    pub fn str(&self, id: StringId) -> &str {
        let (offset, len) = self.strings[id.0 as usize];
        let bytes = &self.string_bytes[offset as usize..(offset + len) as usize];
        // SAFETY (R5 exception): `intern_str` only ever pushes valid
        // UTF-8 from `&str::as_bytes`, and the arena is append-only.
        // Callers must not pass ids minted by `intern_bytes` unless
        // the payload is known to be valid UTF-8 (read those back
        // through `bytes_payload` instead).
        #[allow(unsafe_code)]
        unsafe {
            std::str::from_utf8_unchecked(bytes)
        }
    }

    /// True when `id` is an anonymous struct whose fields are exactly
    /// `"0"`, `"1"`, … `"n-1"` in written order — the tuple-sugar
    /// paren form. The same predicate drives [`InternPool::display`]'s
    /// `(int, str)` vs `{x: int}` rendering, and sema uses it to name
    /// the kind in unknown-field diagnostics.
    pub fn is_tuple_sugar(&self, id: TypeId) -> bool {
        if !matches!(self.kind(id), TypeKind::AnonStruct) {
            return false;
        }
        let view = self.struct_view(id);
        view.fields
            .iter()
            .enumerate()
            .all(|(i, field)| self.str(field.name) == i.to_string())
    }

    /// Returns a `Display` adapter that renders `id` using `self`.
    pub fn display(&self, id: TypeId) -> DisplayType<'_> {
        DisplayType { pool: self, id }
    }
}

impl Default for InternPool {
    fn default() -> Self {
        Self::new()
    }
}

pub struct DisplayType<'a> {
    pool: &'a InternPool,
    id: TypeId,
}

impl fmt::Display for DisplayType<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pool.kind(self.id) {
            TypeKind::Void => write!(f, "void"),
            TypeKind::Bool => write!(f, "bool"),
            TypeKind::Int => write!(f, "int"),
            TypeKind::Str => write!(f, "str"),
            TypeKind::Bytes => write!(f, "bytes"),
            TypeKind::View(ViewKind::Str) => write!(f, "strview"),
            // Inhabited since M8.4.2.
            TypeKind::View(ViewKind::Bytes) => write!(f, "bytesview"),
            TypeKind::View(ViewKind::Slice(elem)) => {
                write!(f, "slice[{}]", self.pool.display(elem))
            }
            TypeKind::Float => write!(f, "float"),
            TypeKind::Error => write!(f, "<error>"),
            TypeKind::Never => write!(f, "never"),
            TypeKind::AnonStruct => {
                let view = self.pool.struct_view(self.id);
                // Tuple-sugar paren form only when the fields are
                // exactly "0", "1", … "n-1" in written order (see
                // [`InternPool::is_tuple_sugar`]); any other shape
                // renders braces.
                let paren_form = self.pool.is_tuple_sugar(self.id);
                let opener = if paren_form { "(" } else { "{" };
                let closer = if paren_form { ")" } else { "}" };
                write!(f, "{opener}")?;
                for (i, field) in view.fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    if paren_form {
                        write!(f, "{}", self.pool.display(field.ty))?;
                    } else {
                        write!(
                            f,
                            "{}: {}",
                            self.pool.str(field.name),
                            self.pool.display(field.ty)
                        )?;
                    }
                }
                // A single-field paren form needs the trailing comma:
                // `(int,)`. (Mirrors the Debug repr in codegen.)
                if paren_form && view.fields.len() == 1 {
                    write!(f, ",")?;
                }
                write!(f, "{closer}")
            }
            TypeKind::Struct => {
                let view = self.pool.struct_view(self.id);
                write!(f, "{}", self.pool.str(view.name))
            }
            TypeKind::Enum | TypeKind::DeclaredError => {
                let view = self.pool.enum_view(self.id);
                write!(f, "{}", self.pool.str(view.name()))
            }
            TypeKind::ErrorSet => {
                let members = self.pool.error_set_view(self.id).members;
                if members.is_empty() {
                    write!(f, "<empty error set>")
                } else {
                    for (index, member) in members.iter().enumerate() {
                        if index != 0 {
                            write!(f, " | ")?;
                        }
                        write!(f, "{}", self.pool.display(*member))?;
                    }
                    Ok(())
                }
            }
            TypeKind::ErrorUnion | TypeKind::InferredErrorUnion => {
                let view = self.pool.error_union_view(self.id);
                let member_count = self.pool.error_set_view(view.error_set).members.len();
                match member_count {
                    0 => write!(f, "!{}", self.pool.display(view.success)),
                    1 => write!(
                        f,
                        "{}!{}",
                        self.pool.display(view.error_set),
                        self.pool.display(view.success)
                    ),
                    _ => write!(
                        f,
                        "({})!{}",
                        self.pool.display(view.error_set),
                        self.pool.display(view.success)
                    ),
                }
            }
        }
    }
}

mod errors;
pub use errors::{ErrorFamilyDependency, ErrorSetView, ErrorUnionView};

#[cfg(test)]
mod tests;
