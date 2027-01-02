//! Declare context-selected or in-band tagged alternatives in a wire layout.

/// Declare an owned or borrowing enum whose variants contain values with layout codecs.
///
/// `inline()` reads and writes one `u8` tag before the selected payload.
/// `external(selector)` asks `selector(&Context) -> u8` which payload layout
/// applies and leaves the tag outside the encoded body. Every tag is an
/// explicit, distinct `u8` literal. Unknown tags return
/// [`LayoutError::Unsupported`](crate::layout::LayoutError::Unsupported), and
/// encoding an external variant that disagrees with its context returns
/// [`LayoutError::Malformed`](crate::layout::LayoutError::Malformed).
///
/// Payload implementations control their own field boundaries. The macro
/// reads no bytes after the selected payload.
///
/// ```
/// use std::num::NonZeroUsize;
///
/// use wireframe::{
///     layout::{
///         Decode,
///         Encode,
///         LayoutBudget,
///         LayoutError,
///         LayoutLimits,
///         LayoutReader,
///         LayoutSession,
///         LayoutWriter,
///     },
///     wire_choice,
/// };
///
/// #[derive(Debug, PartialEq)]
/// struct Octet(u8);
///
/// impl<'input, Context> Decode<'input, Context> for Octet {
///     fn decode(
///         reader: &mut LayoutReader<'input, '_, '_>,
///         _: &Context,
///     ) -> Result<Self, LayoutError> {
///         let value = <u8 as core::convert::TryFrom<u64>>::try_from(reader.bits(8)?)
///             .map_err(|_| LayoutError::Malformed)?;
///         Ok(Self(value))
///     }
/// }
///
/// impl<Context> Encode<Context> for Octet {
///     fn encode(
///         &self,
///         writer: &mut LayoutWriter<'_, '_>,
///         _: &Context,
///     ) -> Result<(), LayoutError> {
///         writer.bits(8, u64::from(self.0))
///     }
/// }
///
/// fn message_tag(version: &u8) -> u8 { *version }
///
/// wire_choice! {
///     #[derive(Debug, PartialEq)]
///     pub enum Message for u8,
///     external(message_tag) {
///         Data(Octet) = 1,
///         Acknowledgement(Octet) = 2,
///     }
/// }
///
/// let bound = NonZeroUsize::new(32).expect("positive limit");
/// let limits = LayoutLimits {
///     input: bound,
///     output: bound,
///     elements: bound,
///     depth: bound,
///     work: bound,
/// };
/// let budget = LayoutBudget::new(NonZeroUsize::MAX, NonZeroUsize::MAX);
/// let message = Message::Data(Octet(0x5a));
/// let mut session = LayoutSession::new(limits, &budget);
/// let mut body = [0];
/// session
///     .encode_into(&message, &1, &mut body)
///     .expect("encode only the payload");
/// assert_eq!(body, [0x5a]);
/// ```
#[macro_export]
macro_rules! wire_choice {
    (
        $(#[$($attr:tt)*])*
        $vis:vis enum $name:ident $(<$lt:lifetime>)? for $ctx:ty,
        $mode:ident($($selector:path)?) {
            $($(#[$($doc:tt)*])* $variant:ident($payload:ty) = $tag:literal),+ $(,)?
        }
    ) => {
        $crate::wire_layout!(@attrs wire_choice [] [] []
            [$(#[$($attr)*])*] [$vis $name [$($lt)?] [$ctx] $mode($($selector)?)]
            $([$(#[$($doc)*])*] [$variant($payload) = $tag])+
        );
    };
    (@emit [$($cfg:tt)*] [$(#[$attr:meta])* $vis:vis $name:ident [$($lt:lifetime)?]
        [$ctx:ty] $mode:ident($($selector:path)?)]
        $([$($condition:tt)*] [$(#[$doc:meta])* $variant:ident($payload:ty) = $tag:literal])+
    ) => {
        $($cfg)*
        $(#[$attr])*
        $vis enum $name $(<$lt>)? {
            $($($condition)* $(#[$doc])* $variant($payload)),+
        }
        $($cfg)*
        $crate::wire_choice!(@impl [$($lt)?] $name [$ctx] [$mode($($selector)?)]
            { $([$($condition)*] $variant($payload) = $tag),+ });
    };
    (@impl [] $name:ident $ctx:tt $mode:tt $variants:tt) => {
        $crate::wire_choice!(@body 'input [] $name $ctx $mode $variants);
    };
    (@impl [$lt:lifetime] $name:ident $ctx:tt $mode:tt $variants:tt) => {
        $crate::wire_choice!(@body $lt [$lt] $name $ctx $mode $variants);
    };
    (@body $input:lifetime [$($lt:lifetime)?] $name:ident [$ctx:ty] $mode:tt {
        $([$($condition:tt)*] $variant:ident($payload:ty) = $tag:literal),+
    }) => {
        $crate::wire_choice!(@assert_distinct $([$($condition)*] $tag),+);
        impl<$input> $crate::layout::Decode<$input, $ctx> for $name $(<$lt>)? {
            fn decode(
                reader: &mut $crate::layout::LayoutReader<$input, '_, '_>,
                context: &$ctx,
            ) -> ::core::result::Result<Self, $crate::layout::LayoutError> {
                let selected: ::core::primitive::u8 =
                    $crate::wire_choice!(@read $mode reader context);
                $(
                    $($condition)*
                    if selected == $tag {
                        return <$payload as $crate::layout::Decode<$input, $ctx>>::decode(
                            reader, context,
                        ).map(Self::$variant);
                    }
                )+
                ::core::result::Result::Err($crate::layout::LayoutError::Unsupported)
            }
        }
        impl $(<$lt>)? $crate::layout::Encode<$ctx> for $name $(<$lt>)? {
            fn encode(
                &self,
                writer: &mut $crate::layout::LayoutWriter<'_, '_>,
                context: &$ctx,
            ) -> ::core::result::Result<(), $crate::layout::LayoutError> {
                match self {
                    $(
                        $($condition)*
                        Self::$variant(payload) => {
                            $crate::wire_choice!(@write $mode writer context $tag);
                            <$payload as $crate::layout::Encode<$ctx>>::encode(payload, writer, context)
                        }
                    )+
                }
            }
        }
    };
    (@read [inline()] $reader:ident $context:ident) => {
        <::core::primitive::u8 as ::core::convert::TryFrom<::core::primitive::u64>>::try_from(
            $reader.bits(8)?,
        ).map_err(|_| $crate::layout::LayoutError::Malformed)?
    };
    (@read [external($selector:path)] $reader:ident $context:ident) => { $selector($context) };
    (@write [inline()] $writer:ident $context:ident $tag:literal) => {
        const WIRE_TAG: ::core::primitive::u8 = $tag;
        $writer.bits(8, ::core::primitive::u64::from(WIRE_TAG))?;
    };
    (@write [external($selector:path)] $writer:ident $context:ident $tag:literal) => {
        if $selector($context) != $tag {
            return ::core::result::Result::Err($crate::layout::LayoutError::Malformed);
        }
    };
    (@assert_distinct $([$($condition:tt)*] $tag:literal),+) => {
        const _: () = {
            const TAGS: &[::core::primitive::u8] = &[$($($condition)* $tag),+];
            let mut first = 0;
            while first < TAGS.len() {
                let mut second = first + 1;
                while second < TAGS.len() {
                    ::core::assert!(
                        TAGS[first] != TAGS[second],
                        "wire_choice! tags must be distinct",
                    );
                    second += 1;
                }
                first += 1;
            }
        };
    };
}
