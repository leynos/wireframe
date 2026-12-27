//! Assertions for the codec-driver boundary BDD world.
//! Extends `CodecDriverBoundaryWorld` from `mod.rs` with wire, fragment, hook,
//! and error checks called by the `then` steps in `tests/steps/`.

use super::*;

impl CodecDriverBoundaryWorld {
    /// Check the default-codec reply wire bytes and payload.
    pub(crate) fn assert_default_reply_layout(&self) -> TestResult<()> {
        let frame = self
            .reply
            .as_ref()
            .ok_or_else(|| TestError::Msg("no reply was read".into()))?;
        let serialized = self
            .reply_serialized
            .as_ref()
            .ok_or_else(|| TestError::Msg("no expected reply was recorded".into()))?;
        ensure(
            frame.wire == encode_default_frame(serialized)?,
            format!(
                "reply wire {:?} differs from the length-prefixed envelope",
                frame.wire
            ),
        )?;
        ensure(
            frame.payload == *serialized,
            "reply payload must be the serialized envelope",
        )
    }

    /// Check the hook observed exactly the one codec-wrapped reply frame.
    pub(crate) fn assert_hook_observed_one_frame(&self) -> TestResult<()> {
        let observed = lock(&self.observed);
        let serialized = self
            .reply_serialized
            .as_ref()
            .ok_or_else(|| TestError::Msg("no expected reply was recorded".into()))?;
        ensure(
            observed.len() == 1,
            format!(
                "the hook must observe one frame, observed {}",
                observed.len()
            ),
        )?;
        ensure(
            observed.first() == Some(serialized),
            format!(
                "the hook must observe the codec-wrapped frame, observed {:?}",
                observed.first()
            ),
        )
    }

    /// Project one fragment field and compare it with `expected`.
    fn assert_fragment_field<T, F>(&self, label: &str, expected: &[T], project: F) -> TestResult<()>
    where
        T: std::fmt::Debug + PartialEq,
        F: Fn(&(u32, bool)) -> T,
    {
        let actual: Vec<T> = self.fragment_records.iter().map(project).collect();
        ensure(
            actual.as_slice() == expected,
            format!("fragment {label} were {actual:?}"),
        )
    }

    /// Check the fragmented reply arrived with indices 0, 1 and 2.
    pub(crate) fn assert_fragment_indices(&self) -> TestResult<()> {
        self.assert_fragment_field("indices", &[0_u32, 1, 2], |(index, _)| *index)
    }

    /// Check only the final fragment carries the final flag.
    pub(crate) fn assert_only_last_fragment_final(&self) -> TestResult<()> {
        self.assert_fragment_field("final flags", &[false, false, true], |(_, is_last)| {
            *is_last
        })
    }

    /// Check the fixed-header reply carries its native header and payload.
    pub(crate) fn assert_fixed_header_reply_layout(&self) -> TestResult<()> {
        let frame = self
            .reply
            .as_ref()
            .ok_or_else(|| TestError::Msg("no reply was read".into()))?;
        let serialized = self
            .reply_serialized
            .as_ref()
            .ok_or_else(|| TestError::Msg("no expected reply was recorded".into()))?;
        ensure(
            frame.wire == encode_fixed_header_frame(serialized, 0)?,
            format!(
                "reply wire {:?} differs from the fixed-header envelope",
                frame.wire
            ),
        )?;
        ensure(
            frame.payload == *serialized,
            "reply payload must be the serialized envelope",
        )?;
        let header = frame
            .fixed
            .ok_or_else(|| TestError::Msg("the fixed header was not parsed".into()))?;
        ensure(
            parse_fixed_header(&frame.wire)? == header,
            "the parsed header must match the wire header",
        )?;
        ensure(
            header.transaction_id == 0,
            format!("fixed header transaction id was {}", header.transaction_id),
        )?;
        ensure(
            usize::try_from(header.payload_len)? == serialized.len(),
            format!("fixed header payload length was {}", header.payload_len),
        )?;
        ensure(
            usize::try_from(header.frame_len)? == serialized.len() + FIXED_HEADER_LEN,
            format!("fixed header frame length was {}", header.frame_len),
        )?;
        ensure(
            header.reserved == 0,
            format!("reserved fixed-header bytes were {}", header.reserved),
        )
    }

    /// Check the pushed frame is the documented layout of its payload.
    pub(crate) fn assert_pushed_frame_layout(&self) -> TestResult<()> {
        let frame = self
            .pushed
            .as_ref()
            .ok_or_else(|| TestError::Msg("no pushed frame was read".into()))?;
        ensure(
            frame.wire == encode_default_frame(PUSH_PAYLOAD)?,
            format!("pushed wire {:?} differs from the frame layout", frame.wire),
        )?;
        ensure(
            frame.payload == PUSH_PAYLOAD,
            "pushed payload must be unchanged",
        )
    }

    /// Check the serialization failure closed the connection with no bytes.
    pub(crate) fn assert_no_reply_bytes(&self) -> TestResult<()> {
        match &self.reply_bytes {
            ReplyObservation::Closed => Ok(()),
            ReplyObservation::Received(bytes) => Err(TestError::Msg(format!(
                "expected no reply bytes, received {bytes:?}"
            ))),
            ReplyObservation::NotRead => Err(TestError::Msg("the connection was not read".into())),
        }
    }

    /// Check the peer received exactly the first fragment frame.
    pub(crate) fn assert_first_fragment_received(&self) -> TestResult<()> {
        let captured = self
            .stream_captured
            .as_ref()
            .ok_or_else(|| TestError::Msg("the connection did not run".into()))?;
        let expected = self
            .expected_first_fragment
            .as_ref()
            .ok_or_else(|| TestError::Msg("no expected first fragment was recorded".into()))?;
        ensure(
            captured == expected,
            format!(
                "captured {} bytes differ from the {} byte first fragment frame",
                captured.len(),
                expected.len()
            ),
        )
    }

    /// Check the failed second write ended the connection with an error.
    pub(crate) fn assert_write_error_reported(&self) -> TestResult<()> {
        let attempts = self.stream_attempts.ok_or_else(|| {
            TestError::Msg("the connection write attempts were not recorded".into())
        })?;
        ensure(
            attempts == 2,
            format!("expected two write attempts, observed {attempts}"),
        )?;
        let error = self
            .stream_error
            .as_ref()
            .ok_or_else(|| TestError::Msg("the connection did not report an error".into()))?;
        ensure(
            error.contains("scripted write failure"),
            format!("unexpected failure: {error}"),
        )
    }

    /// Check every frame the raw peer read has the documented layout.
    pub(crate) fn assert_client_frames_match_layout(&self) -> TestResult<()> {
        let frames = self
            .client_frames
            .as_ref()
            .ok_or_else(|| TestError::Msg("the peer did not record frames".into()))?;
        let first_body = STREAM_BODY
            .get(..STREAM_CHUNK)
            .ok_or("the stream body must cover the first chunk")?;
        let second_body = STREAM_BODY
            .get(STREAM_CHUNK..)
            .ok_or("the stream body must cover the second chunk")?;
        let mut first_chunk = STREAM_HEADER.to_vec();
        first_chunk.extend_from_slice(first_body);
        let mut second_chunk = STREAM_HEADER.to_vec();
        second_chunk.extend_from_slice(second_body);
        let expected = [
            encode_default_frame(&serialize_envelope(
                ROUTE,
                Some(CORRELATION),
                CLIENT_REQUEST,
            )?)?,
            encode_default_frame(&first_chunk)?,
            encode_default_frame(&second_chunk)?,
        ];
        ensure(
            frames.len() == expected.len(),
            format!("expected 3 frames, read {}", frames.len()),
        )?;
        for (index, (frame, wire)) in frames.iter().zip(expected.iter()).enumerate() {
            ensure(
                frame.wire == *wire,
                format!("frame {index} wire {:?} differs from {wire:?}", frame.wire),
            )?;
        }
        Ok(())
    }
}

impl CodecDriverBoundaryWorld {
    /// Start a default-codec server with a non-mutating recording hook.
    pub(crate) async fn start_default_recording_server(&mut self) -> TestResult<()> {
        let observed = Arc::new(Mutex::new(Vec::new()));
        let protocol = RecordingHookProtocol::<Bytes>::new(Arc::clone(&observed));
        let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
            .route_response(ROUTE, reply_handler(REPLY_PAYLOAD.to_vec()))?
            .with_protocol(protocol);
        self.install_server(app, ServerKind::Default).await?;
        self.observed = observed;
        self.reply_serialized = Some(serialize_envelope(ROUTE, Some(CORRELATION), REPLY_PAYLOAD)?);
        Ok(())
    }

    /// Start a default-codec server whose reply needs three fragments.
    pub(crate) async fn start_fragmented_server(&mut self) -> TestResult<()> {
        let (config, cap) = fragmentation()?;
        let payload = vec![0x5a; cap.saturating_mul(2).saturating_add(1)];
        let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
            .route_response(ROUTE, reply_handler(payload))?
            .fragmentation(Some(config));
        self.install_server(app, ServerKind::Default).await
    }

    /// Start a server using the fixed-header example codec.
    pub(crate) async fn start_fixed_header_server(&mut self) -> TestResult<()> {
        let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
            .with_codec(FixedHeaderFrameCodec::new(1024))
            .route_response(ROUTE, reply_handler(REPLY_PAYLOAD.to_vec()))?;
        self.install_server(app, ServerKind::FixedHeader).await?;
        self.reply_serialized = Some(serialize_envelope(ROUTE, Some(CORRELATION), REPLY_PAYLOAD)?);
        Ok(())
    }

    /// Start a server that pushes one frame during connection setup.
    pub(crate) async fn start_push_server(&mut self) -> TestResult<()> {
        let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
            .with_protocol(PushOnSetupProtocol::new(Bytes::from_static(PUSH_PAYLOAD)));
        self.install_server(app, ServerKind::Default).await
    }

    /// Start a server whose serializer refuses every outbound reply.
    pub(crate) async fn start_rejecting_serializer_server(&mut self) -> TestResult<()> {
        let app = WireframeApp::<RejectingSerializer, (), Envelope>::with_serializer(
            RejectingSerializer,
        )?
        .route_response(ROUTE, reply_handler(REPLY_PAYLOAD.to_vec()))?;
        self.install_server(app, ServerKind::Default).await
    }

    /// Prepare an in-memory connection whose second write fails.
    pub(crate) async fn prepare_failing_stream_connection(&mut self) -> TestResult<()> {
        let (config, cap) = fragmentation()?;
        let payload = vec![0x33; cap.saturating_mul(2).saturating_add(1)];
        let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
            .route_response(ROUTE, reply_handler(payload.clone()))?
            .fragmentation(Some(config));
        let prepared = app
            .prepare()
            .await
            .map_err(|error| format!("prepare failed: {error}"))?;
        let header = FragmentHeader::new(MessageId::new(0), FragmentIndex::zero(), false);
        let first_chunk = payload
            .get(..cap)
            .ok_or("the payload must cover one fragment")?;
        let encoded = encode_fragment_payload(header, first_chunk)?;
        let serialized = serialize_envelope(ROUTE, Some(CORRELATION), &encoded)?;
        self.expected_first_fragment = Some(encode_default_frame(&serialized)?);
        self.prepared = Some(prepared);
        Ok(())
    }
}
