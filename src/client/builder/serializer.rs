//! Serializer configuration methods for `WireframeClientBuilder`.

use super::WireframeClientBuilder;
use crate::serializer::Serializer;

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
{
    /// Replace the serializer used for encoding and decoding messages.
    ///
    /// Fragmentation and message assembly are serializer-bound: their envelope
    /// operations are built for the serializer installed at the time. Changing
    /// the serializer therefore clears both layers, and a caller that wants
    /// them must reinstall them after the change.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{client::WireframeClientBuilder, serializer::BincodeSerializer};
    ///
    /// let builder = WireframeClientBuilder::new().serializer(BincodeSerializer);
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn serializer<Ser>(self, serializer: Ser) -> WireframeClientBuilder<Ser, P, C, F, T>
    where
        Ser: Serializer + Send + Sync,
    {
        builder_field_update!(self, serializer = serializer)
    }
}
