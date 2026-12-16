//! Macros shared across the AST implementation.

/// Generates `as_*`, `into_*`, and `unwrap_*` accessors for an enum whose
/// variants each wrap a single value.
///
/// Invoke it inside the enum's `impl` block. Name the enum, then list each
/// method suffix with its variant and inner type, such as
/// `Expr { literal: Literal(LiteralExpr<N>) }`.
///
/// To generate only some accessors, list their kinds after the enum name, such
/// as `StringPart(unwrap) { text: Text(StringText<N::Token>) }`.
#[macropol::macropol]
macro_rules! enum_accessors {
    (
        @as $name:ident {
            $($suffix:ident: $variant:ident($inner:ident<$($generic:ty),+>)),+ $(,)?
        }
    ) => {
        paste::paste! {
            $(
                /// Attempts to get a reference to the inner [`$&inner`].
                ///
                /// * If `self` is a [`$&name::$&variant`], then a reference to the
                ///   inner [`$&inner`] is returned wrapped in [`Some`].
                /// * Else, [`None`] is returned.
                pub fn [<as_ $suffix>](&self) -> Option<&$inner<$($generic),+>> {
                    match self {
                        $name::$variant(inner) => Some(inner),
                        _ => None,
                    }
                }
            )+
        }
    };
    (
        @into $name:ident {
            $($suffix:ident: $variant:ident($inner:ident<$($generic:ty),+>)),+ $(,)?
        }
    ) => {
        paste::paste! {
            $(
                /// Consumes `self` and attempts to return the inner [`$&inner`].
                ///
                /// * If `self` is a [`$&name::$&variant`], then the inner
                ///   [`$&inner`] is returned wrapped in [`Some`].
                /// * Else, [`None`] is returned.
                pub fn [<into_ $suffix>](self) -> Option<$inner<$($generic),+>> {
                    match self {
                        $name::$variant(inner) => Some(inner),
                        _ => None,
                    }
                }
            )+
        }
    };
    (
        @unwrap $name:ident {
            $($suffix:ident: $variant:ident($inner:ident<$($generic:ty),+>)),+ $(,)?
        }
    ) => {
        paste::paste! {
            $(
                /// Consumes `self` and returns the inner [`$&inner`].
                ///
                /// # Panics
                ///
                /// Panics if `self` is not a [`$&name::$&variant`].
                pub fn [<unwrap_ $suffix>](self) -> $inner<$($generic),+> {
                    match self {
                        $name::$variant(inner) => inner,
                        _ => panic!("expected `$&name::$&variant` but got a different variant"),
                    }
                }
            )+
        }
    };
    ($name:ident($($kind:ident),+) $variants:tt) => {
        $(enum_accessors!(@$kind $name $variants);)+
    };
    ($name:ident $variants:tt) => {
        enum_accessors!($name(as, into, unwrap) $variants);
    };
}
