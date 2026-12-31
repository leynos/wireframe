//! Generate bounded field operations without adding backend traits to consumers.

/// Declare a named body and its context-dependent layout in wire order.
///
/// Use `big(n)` and `little(n)` for unsigned integers of one to eight bytes.
/// `bits(n)` consumes one to 64 bits, most significant first. `padded_bits(n)`
/// also checks or writes zero padding up to the next byte boundary.
/// `when(predicate, field(...))` uses a function of the immutable context to
/// select an optional field. A mismatched presence is an encoding error.
///
/// `bytes(length)` borrows a byte string. `shared(length)` retains a charged
/// view from a shared input. `nested(length)` calls a custom field's bounded
/// implementation with the same context. Each length names a preceding
/// unsigned field. Supply one lifetime for a borrowing declaration.
///
/// ```
/// use wireframe::wire_layout;
///
/// wire_layout! {
///     #[derive(Debug, PartialEq)]
///     struct Request<'a> for () {
///         length: u8 => big(1),
///         name: &'a [u8] => bytes(length),
///     }
/// }
/// let value = Request {
///     length: 2,
///     name: b"OK",
/// };
/// assert_eq!(value.name.len(), usize::from(value.length));
/// ```
#[macro_export]
macro_rules! wire_layout {
    ($(#[$attr:meta])* $vis:vis struct $name:ident $(<$borrow:lifetime>)? for $ctx:ty {
        $($(#[$doc:meta])* $scope:vis $field:ident : $ty:ty => $kind:ident($($arg:tt)*)),+ $(,)?
    }) => {
        $(#[$attr])*
        $vis struct $name $(<$borrow>)? {
            $($(#[$doc])* $scope $field: $ty),+
        }
        $crate::wire_layout!(@impl [$($borrow)?] $name [$ctx]
            { $($field : $ty => $kind($($arg)*)),+ });
    };
    (@impl [] $name:ident $ctx:tt $fields:tt) => {
        $crate::wire_layout!(@body 'wire [] $name $ctx $fields);
    };
    (@impl [$lt:lifetime] $name:ident $ctx:tt $fields:tt) => {
        $crate::wire_layout!(@body $lt [$lt] $name $ctx $fields);
    };
    (@body $input:lifetime [$($borrow:lifetime)?] $name:ident [$ctx:ty] {
        $($field:ident : $ty:ty => $kind:ident($($arg:tt)*)),+
    }) => {
        impl<$input> $crate::layout::Decode<$input, $ctx> for $name $(<$borrow>)? {
            fn decode(
                reader: &mut $crate::layout::LayoutReader<$input, '_, '_>,
                _context: &$ctx,
            ) -> ::core::result::Result<Self, $crate::layout::LayoutError> {
                $(let $field: $ty = reader.field(::core::stringify!($field), |reader| {
                    ::core::result::Result::Ok($crate::wire_layout!(@read reader _context $kind($($arg)*)))
                })?;)+
                ::core::result::Result::Ok(Self { $($field),+ })
            }
        }

        impl $(<$borrow>)? $crate::layout::Encode<$ctx> for $name $(<$borrow>)? {
            fn encode(
                &self,
                writer: &mut $crate::layout::LayoutWriter<'_, '_>,
                _context: &$ctx,
            ) -> ::core::result::Result<(), $crate::layout::LayoutError> {
                $(writer.field(::core::stringify!($field), |writer| {
                    $crate::wire_layout!(@write writer _context self [&self.$field] $kind($($arg)*));
                    ::core::result::Result::Ok(())
                })?;)+
                ::core::result::Result::Ok(())
            }
        }
    };
    (@order big) => { $crate::frame::Endianness::Big };
    (@order little) => { $crate::frame::Endianness::Little };
    (@order $other:ident) => { ::core::compile_error!("expected big or little byte order") };
    (@width $n:literal $max:literal) => {{
        const { ::core::assert!($n > 0 && $n <= $max, "invalid field width"); }
        $n
    }};
    (@size $value:expr) => {
        <usize as ::core::convert::TryFrom<_>>::try_from($value)
            .map_err(|_| $crate::layout::LayoutError::Limit)?
    };
    (@number $value:expr) => {
        ::core::convert::TryFrom::try_from($value)
            .map_err(|_| $crate::layout::LayoutError::Malformed)?
    };
    (@read $r:ident $c:ident when($predicate:path, $kind:ident($($arg:tt)*))) => {
        if $predicate($c) {
            ::core::option::Option::Some($crate::wire_layout!(@read $r $c $kind($($arg)*)))
        } else {
            ::core::option::Option::None
        }
    };
    (@read $r:ident $c:ident bytes($count:ident)) => {{
        let length = $crate::wire_layout!(@size $count);
        $r.counted_bytes(length)?
    }};
    (@read $r:ident $c:ident shared($count:ident)) => {{
        let length = $crate::wire_layout!(@size $count);
        $r.shared(length)?
    }};
    (@read $r:ident $c:ident nested($count:ident)) => {
        $r.nested($crate::wire_layout!(@size $count), $c)?
    };
    (@read $r:ident $c:ident padded_bits($n:literal)) => {{
        let value = $crate::wire_layout!(@read $r $c bits($n));
        $r.padding()?;
        value
    }};
    (@read $r:ident $c:ident bits($n:literal)) => {
        $crate::wire_layout!(@number $r.bits($crate::wire_layout!(@width $n 64))?)
    };
    (@read $r:ident $c:ident seek($($arg:tt)*)) => {
        ::core::compile_error!("seek is unsupported in a forward-only layout reader")
    };
    (@read $r:ident $c:ident $order:ident($n:literal)) => {
        $crate::wire_layout!(@number $r.integer(
            $crate::wire_layout!(@width $n 8), $crate::wire_layout!(@order $order)
        )?)
    };
    (@write $w:ident $c:ident $this:ident [$value:expr] when($predicate:path, $kind:ident($($arg:tt)*))) => {
        match ($predicate($c), $value) {
            (true, ::core::option::Option::Some(inner)) => {
                $crate::wire_layout!(@write $w $c $this [inner] $kind($($arg)*));
            }
            (false, ::core::option::Option::None) => {}
            _ => return ::core::result::Result::Err($crate::layout::LayoutError::Malformed),
        }
    };
    (@write $w:ident $c:ident $this:ident [$value:expr] shared($count:ident)) => {
        $crate::wire_layout!(@write $w $c $this [($value).as_slice()] bytes($count))
    };
    (@write $w:ident $c:ident $this:ident [$value:expr] bytes($count:ident)) => {{
        let length = $crate::wire_layout!(@size $this.$count);
        if length != ($value).len() {
            return ::core::result::Result::Err($crate::layout::LayoutError::Malformed);
        }
        $w.collection(length)?;
        $w.bytes($value)?;
    }};
    (@write $w:ident $c:ident $this:ident [$value:expr] nested($count:ident)) => {
        $w.nested($crate::wire_layout!(@size $this.$count), $value, $c)?
    };
    (@write $w:ident $c:ident $this:ident [$value:expr] padded_bits($n:literal)) => {{
        $crate::wire_layout!(@write $w $c $this [$value] bits($n));
        $w.padding()?;
    }};
    (@write $w:ident $c:ident $this:ident [$value:expr] bits($n:literal)) => {
        $w.bits($crate::wire_layout!(@width $n 64), ::core::primitive::u64::from(*$value))?
    };
    (@write $w:ident $c:ident $this:ident [$value:expr] seek($($arg:tt)*)) => {
        ::core::compile_error!("seek is unsupported in a forward-only layout writer")
    };
    (@write $w:ident $c:ident $this:ident [$value:expr] $order:ident($n:literal)) => {
        $w.integer($crate::wire_layout!(@width $n 8), $crate::wire_layout!(@order $order),
            ::core::primitive::u64::from(*$value))?
    };
    (@read $r:ident $c:ident $($bad:tt)*) => { ::core::compile_error!("unsupported layout field") };
    (@write $w:ident $c:ident $this:ident [$value:expr] $($bad:tt)*) => {
        ::core::compile_error!("unsupported layout field")
    };
}
