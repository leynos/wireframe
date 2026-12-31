//! Declare context-selected or in-band tagged alternatives in a wire layout.

/// Declare an owned enum whose variants contain values with layout codecs.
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
        $(#[$enum_attribute:meta])*
        $visibility:vis enum $name:ident for $context:ty,
        inline() {
            $(
                $(#[$variant_attribute:meta])*
                $variant:ident($payload:ty) = $tag:literal
            ),+ $(,)?
        }
    ) => {
        $crate::wire_choice!(@assert_distinct $($tag),+);

        $(#[$enum_attribute])*
        $visibility enum $name {
            $(
                $(#[$variant_attribute])*
                $variant($payload),
            )+
        }

        impl<'input> $crate::layout::Decode<'input, $context> for $name {
            fn decode(
                reader: &mut $crate::layout::LayoutReader<'input, '_, '_>,
                context: &$context,
            ) -> ::core::result::Result<Self, $crate::layout::LayoutError> {
                let tag = <::core::primitive::u8 as
                    ::core::convert::TryFrom<::core::primitive::u64>>::try_from(
                        reader.bits(8)?,
                    )
                    .map_err(|_| $crate::layout::LayoutError::Malformed)?;

                $crate::wire_choice!(@decode tag, reader, context, 'input, $context,
                    $($variant($payload) = $tag),+)
            }
        }

        impl $crate::layout::Encode<$context> for $name {
            fn encode(
                &self,
                writer: &mut $crate::layout::LayoutWriter<'_, '_>,
                context: &$context,
            ) -> ::core::result::Result<(), $crate::layout::LayoutError> {
                match self {
                    $(
                        Self::$variant(payload) => {
                            const WIRE_TAG: ::core::primitive::u8 = $tag;
                            writer.bits(
                                8,
                                ::core::primitive::u64::from(WIRE_TAG),
                            )?;
                            <$payload as $crate::layout::Encode<$context>>::encode(
                                payload,
                                writer,
                                context,
                            )
                        }
                    )+
                }
            }
        }
    };
    (
        $(#[$enum_attribute:meta])*
        $visibility:vis enum $name:ident for $context:ty,
        external($selector:path) {
            $(
                $(#[$variant_attribute:meta])*
                $variant:ident($payload:ty) = $tag:literal
            ),+ $(,)?
        }
    ) => {
        $crate::wire_choice!(@assert_distinct $($tag),+);

        $(#[$enum_attribute])*
        $visibility enum $name {
            $(
                $(#[$variant_attribute])*
                $variant($payload),
            )+
        }

        impl<'input> $crate::layout::Decode<'input, $context> for $name {
            fn decode(
                reader: &mut $crate::layout::LayoutReader<'input, '_, '_>,
                context: &$context,
            ) -> ::core::result::Result<Self, $crate::layout::LayoutError> {
                $crate::wire_choice!(@decode $selector(context), reader, context, 'input, $context,
                    $($variant($payload) = $tag),+)
            }
        }

        impl $crate::layout::Encode<$context> for $name {
            fn encode(
                &self,
                writer: &mut $crate::layout::LayoutWriter<'_, '_>,
                context: &$context,
            ) -> ::core::result::Result<(), $crate::layout::LayoutError> {
                match self {
                    $(
                        Self::$variant(payload) => {
                            if $selector(context) != $tag {
                                return ::core::result::Result::Err(
                                    $crate::layout::LayoutError::Malformed,
                                );
                            }
                            <$payload as $crate::layout::Encode<$context>>::encode(
                                payload,
                                writer,
                                context,
                            )
                        }
                    )+
                }
            }
        }
    };
    // Check uniqueness once in the declaration, including for a full u8
    // vocabulary. A wildcard match arm would be unreachable in that case.
    (@decode $selector:expr, $reader:ident, $context:ident, $input:lifetime, $ctx:ty,
        $($variant:ident($payload:ty) = $tag:literal),+) => {{
        let selected: ::core::primitive::u8 = $selector;
        $(
            if selected == $tag {
                return <$payload as $crate::layout::Decode<$input, $ctx>>::decode(
                    $reader, $context,
                ).map(Self::$variant);
            }
        )+
        ::core::result::Result::Err($crate::layout::LayoutError::Unsupported)
    }};
    (@assert_distinct $($tag:literal),+ $(,)?) => {
        const _: () = {
            const TAGS: &[::core::primitive::u8] = &[$($tag),+];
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
