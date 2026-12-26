//! The shape of what processes of different builds of Elfo may find in the memory they share.
//!
//! Every structure in a named section is [`Shared`]: [`shared!`](crate::shape::shared) works out,
//! when Elfo is compiled, a number that changes when a field is added, removed, renamed, moved or
//! resized, or a constant that sets the format changes. The helpers that make and open sections
//! ask for a [`Name`], and a name is of one of two kinds:
//!
//! - [`Name::shaped`]: the number is in the name, so two builds that disagree on the structure
//!   each have a section of their own;
//! - [`Name::fixed`]: what coordinates every version on the machine (locks, ports, addresses) keeps
//!   one name, and the structure has to be [`Fixed`]: the build fails when its number changes.

use std::marker::PhantomData;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicI64, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize,
};

pub trait Shared {
    const SHAPE: u64;
}

/// A structure whose number is written down ([`fixed!`](crate::shape::fixed)), because every
/// version of Elfo uses the same section of it.
pub trait Fixed: Shared {}

/// FNV-1a.
const START: u64 = 0xcbf2_9ce4_8422_2325;

const fn byte(hash: u64, b: u8) -> u64 {
    (hash ^ b as u64).wrapping_mul(0x0100_0000_01b3)
}

pub const fn mix(mut hash: u64, value: u64) -> u64 {
    let bytes = value.to_le_bytes();
    let mut i = 0;
    while i < bytes.len() {
        hash = byte(hash, bytes[i]);
        i += 1;
    }
    hash
}

const fn text(mut hash: u64, s: &str) -> u64 {
    let mut i = 0;
    while i < s.len() {
        hash = byte(hash, s.as_bytes()[i]);
        i += 1;
    }
    mix(hash, s.len() as u64)
}

/// What the shape of any type starts from.
pub const fn sized<T>() -> u64 {
    mix(mix(START, size_of::<T>() as u64), align_of::<T>() as u64)
}

/// Adds a field, whose type `_get` tells without its being written again.
pub const fn field<S, T: Shared>(hash: u64, name: &str, at: usize, _get: fn(&S) -> &T) -> u64 {
    mix(mix(text(hash, name), at as u64), T::SHAPE)
}

pub const fn many(shapes: &[u64]) -> u64 {
    let (mut hash, mut i) = (START, 0);
    while i < shapes.len() {
        hash = mix(hash, shapes[i]);
        i += 1;
    }
    hash
}

/// `shared!(T { a, b, c })`, or `shared!(T { a, b, c } SLOTS, GRAIN)` with the constants that set
/// the format besides the fields. A field left out does not compile.
macro_rules! shared {
    (impl[$($generic:tt)*] $t:ty { $($f:tt),* $(,)? } $($constant:expr),* $(,)?) => {
        impl<$($generic)*> $crate::shape::Shared for $t {
            const SHAPE: u64 = {
                let _every_field: fn(&Self) = |s| {
                    let Self { $($f: _),* } = s;
                };
                let hash = $crate::shape::sized::<Self>();
                $(let hash = $crate::shape::field::<Self, _>(
                    hash,
                    stringify!($f),
                    std::mem::offset_of!(Self, $f),
                    |s| &s.$f,
                );)*
                $(let hash = $crate::shape::mix(hash, $constant as u64);)*
                hash
            };
        }
    };
    ($t:ident { $($f:tt),* $(,)? } $($constant:expr),* $(,)?) => {
        $crate::shape::shared!(impl[] $t { $($f),* } $($constant),*);
    };
}
pub(crate) use shared;

/// `fixed!(T = 0x…)`: the format every version of Elfo on the machine uses. To change it is to
/// define another one, with another name and a rule for the versions that only know this.
macro_rules! fixed {
    ($t:ty = $shape:literal) => {
        impl $crate::shape::Fixed for $t {}
        const _: () = assert!(
            <$t as $crate::shape::Shared>::SHAPE == $shape,
            "the older versions of Elfo use this table with another format: \
             give the new one a name of its own and a rule to live with them"
        );
        // For the error to tell both numbers.
        const _: [(); <$t as $crate::shape::Shared>::SHAPE as usize] = [(); $shape];
    };
}
pub(crate) use fixed;

/// The shapes of some types.
macro_rules! shapes {
    ($($t:ty),* $(,)?) => { &[$(<$t as $crate::shape::Shared>::SHAPE),*] };
}
pub(crate) use shapes;

macro_rules! plain {
    ($($t:ty)*) => {
        $(impl Shared for $t {
            const SHAPE: u64 = text(sized::<$t>(), stringify!($t));
        })*
    };
}

plain! {
    bool u8 u16 u32 u64 usize i32 i64
    AtomicBool AtomicU8 AtomicU16 AtomicU32 AtomicU64 AtomicUsize AtomicI32 AtomicI64
}

impl<T: Shared, const N: usize> Shared for [T; N] {
    const SHAPE: u64 = mix(mix(sized::<Self>(), N as u64), T::SHAPE);
}

impl<A: Shared, B: Shared> Shared for (A, B) {
    const SHAPE: u64 = {
        let hash = field::<Self, A>(sized::<Self>(), "0", std::mem::offset_of!(Self, 0), |s| {
            &s.0
        });
        field::<Self, B>(hash, "1", std::mem::offset_of!(Self, 1), |s| &s.1)
    };
}

impl<A: Shared, B: Shared, C: Shared> Shared for (A, B, C) {
    const SHAPE: u64 = {
        let hash = field::<Self, A>(sized::<Self>(), "0", std::mem::offset_of!(Self, 0), |s| {
            &s.0
        });
        let hash = field::<Self, B>(hash, "1", std::mem::offset_of!(Self, 1), |s| &s.1);
        field::<Self, C>(hash, "2", std::mem::offset_of!(Self, 2), |s| &s.2)
    };
}

/// The name of a section that holds a `T`.
pub struct Name<T> {
    text: String,
    of: PhantomData<fn() -> T>,
}

impl<T: Shared> Name<T> {
    /// For those who know this very structure: another shape is another name.
    pub fn shaped(kind: &str, which: &str) -> Self {
        Self::new(format!("{kind}-{:016x}-{which}", T::SHAPE))
    }

    /// The same for every version of Elfo.
    pub fn fixed(name: &str) -> Self
    where
        T: Fixed,
    {
        Self::new(name.to_string())
    }

    fn new(name: String) -> Self {
        Self {
            text: format!(r"Local\elfo-{name}"),
            of: PhantomData,
        }
    }

    /// The same section of a process in the sandbox, seen from outside of it.
    pub fn in_sandbox(&self) -> Option<Self> {
        let text = self.text.strip_prefix(r"Local\")?;
        let text = format!(r"Local\{}\{text}", crate::sandbox::named_objects()?);
        Some(Self {
            text,
            of: PhantomData,
        })
    }

    /// The name of what goes with the section.
    pub fn with(&self, more: &str) -> Vec<u16> {
        self.text
            .encode_utf16()
            .chain(more.encode_utf16())
            .chain([0])
            .collect()
    }

    pub fn wide(&self) -> Vec<u16> {
        self.with("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of `struct S { fields }`, which has the same name whatever its fields.
    macro_rules! shape {
        ({ $($f:ident: $t:ty),* } $($constant:expr),*) => {{
            #[repr(C)]
            #[allow(dead_code)]
            struct S { $($f: $t),* }
            shared!(S { $($f),* } $($constant),*);
            S::SHAPE
        }};
    }

    #[test]
    fn the_same_structure_has_the_same_shape() {
        let once = shape!({ a: u32, b: AtomicU64, c: [u8; 16] } 64);
        assert_eq!(once, shape!({ a: u32, b: AtomicU64, c: [u8; 16] } 64));
    }

    #[test]
    fn any_change_of_a_structure_changes_its_shape() {
        let shapes = [
            shape!({ a: u32, b: u32, c: [u8; 16] } 64),
            // A field more, that fits what was left at the end; one less; and a new name.
            shape!({ a: u32, b: u32, c: [u8; 16], d: u32 } 64),
            shape!({ a: u32, c: [u8; 16] } 64),
            shape!({ a: u32, e: u32, c: [u8; 16] } 64),
            // Two of the same type that change places.
            shape!({ b: u32, a: u32, c: [u8; 16] } 64),
            // The same bytes, told apart in another way.
            shape!({ a: u32, b: u32, c: [u16; 8] } 64),
            shape!({ a: u32, b: AtomicU32, c: [u8; 16] } 64),
            shape!({ a: u32, b: u32, c: [u8; 32] } 64),
            shape!({ a: u32, b: u32, c: [u8; 16] } 128),
            shape!({ a: u32, b: u32, c: [u8; 16] }),
        ];
        for (i, a) in shapes.iter().enumerate() {
            assert!(!shapes[..i].contains(a), "shape {i} is that of another");
        }
    }

    #[test]
    fn a_change_inside_a_field_reaches_the_shape_of_the_whole() {
        #[allow(dead_code)]
        struct Old {
            x: u32,
            y: u32,
        }
        #[allow(dead_code)]
        struct New {
            y: u32,
            x: u32,
        }
        shared!(Old { x, y });
        shared!(New { y, x });
        assert_ne!(shape!({ a: [Old; 4] }), shape!({ a: [New; 4] }));
        assert_ne!(shape!({ a: (u8, Old) }), shape!({ a: (u8, New) }));
    }

    #[test]
    fn a_section_of_another_shape_has_another_name() {
        #[allow(dead_code)]
        struct Old {
            x: u32,
        }
        #[allow(dead_code)]
        struct New {
            x: u64,
        }
        shared!(Old { x });
        shared!(New { x });
        let old = Name::<Old>::shaped("kind", "7").wide();
        assert_eq!(old, Name::<Old>::shaped("kind", "7").wide());
        assert_ne!(old, Name::<New>::shaped("kind", "7").wide());
    }
}
