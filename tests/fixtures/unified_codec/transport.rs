//! Transport helpers for `UnifiedCodecWorld`.
//!
//! Contains the low-level send, receive, fragmentation, and reassembly
//! utilities used by the fixture's public async methods.

#[path = "../../common/unified_codec_transport.rs"]
mod unified_codec_transport;

use std::{num::NonZeroUsize, sync::atomic::Ordering, time::Duration};

use futures::{SinkExt, StreamExt};
use tokio::{io::AsyncWriteExt, time::timeout};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, Packet},
    correlation::CorrelatableFrame,
    fragment::{
        FragmentationConfig,
        Fragmenter,
        ReassembledMessage,
        Reassembler,
        decode_fragment_payload,
        encode_fragment_payload,
    },
    serializer::{BincodeSerializer, Serializer},
};

use self::unified_codec_transport::{recv_one, send_one};
use super::{CORRELATION, ROUTE_ID, TestResult, UnifiedCodecWorld};

impl UnifiedCodecWorld {
    /// Send a single payload of the given size to the server.
    ///
    /// # Errors
    /// Returns an error if serialization or sending fails.
    pub async fn send_payload(&mut self, size: usize) -> TestResult {
        let payload = vec![b'P'; size];
        let request = Envelope::new(ROUTE_ID, CORRELATION, payload.clone());
        self.sent_payloads.push(payload);

        let client = self.client.as_mut().ok_or("client not started")?;
        send_one(client, &request).await?;
        client.get_mut().shutdown().await?;
        Ok(())
    }

    /// Send a fragmented payload of the given size to the server.
    ///
    /// # Errors
    /// Returns an error if fragmentation, serialization, or sending fails.
    pub async fn send_fragmented_payload(&mut self, size: usize) -> TestResult {
        let config = self.fragmentation.ok_or("fragmentation not configured")?;
        let payload = vec![b'F'; size];
        let request = Envelope::new(ROUTE_ID, CORRELATION, payload.clone());
        self.sent_payloads.push(payload);

        let fragmenter = Fragmenter::new(config.fragment_payload_cap);
        let envelopes = Self::fragment_envelope(&request, &fragmenter)?;

        let client = self.client.as_mut().ok_or("client not started")?;
        Self::send_envelopes(client, &envelopes).await?;
        SinkExt::<bytes::Bytes>::flush(&mut *client).await?;
        client.get_mut().shutdown().await?;
        Ok(())
    }

    /// Send multiple sequential payloads.
    ///
    /// # Errors
    /// Returns an error if serialization or sending fails.
    pub async fn send_sequential_payloads(&mut self, count: usize, size: usize) -> TestResult {
        let client = self.client.as_mut().ok_or("client not started")?;

        for i in 0..count {
            let payload = vec![i.try_into().unwrap_or(0); size];
            let request = Envelope::new(ROUTE_ID, CORRELATION, payload.clone());
            self.sent_payloads.push(payload);
            send_one(client, &request).await?;
        }
        client.get_mut().shutdown().await?;
        Ok(())
    }

    /// Drain the handler channel and store observed payloads.
    ///
    /// # Errors
    /// Returns an error if the handler channel times out.
    pub async fn collect_handler_payloads(&mut self) -> TestResult {
        let rx = self.handler_rx.as_mut().ok_or("handler rx not started")?;
        let expected_count = self.sent_payloads.len();

        for _ in 0..expected_count {
            let observed = timeout(Duration::from_secs(2), rx.recv())
                .await?
                .ok_or("handler payload missing")?;
            self.handler_observed.push(observed);
        }
        Ok(())
    }

    /// Read a single unfragmented response.
    ///
    /// # Errors
    /// Returns an error if reading or deserialization fails.
    pub async fn collect_single_response(&mut self) -> TestResult {
        let client = self.client.as_mut().ok_or("client not started")?;
        let response = recv_one(client).await?;
        let correlation = response.correlation_id();
        let payload = response.into_parts().into_payload();

        self.response_correlations.push(correlation);
        self.last_response_fragmented = Some(decode_fragment_payload(&payload)?.is_some());
        self.response_payloads.push(payload);
        Ok(())
    }

    /// Read a fragmented response and reassemble it.
    ///
    /// # Errors
    /// Returns an error if reading or reassembly fails.
    pub async fn collect_fragmented_response(&mut self) -> TestResult {
        let config = self.fragmentation.ok_or("fragmentation not configured")?;
        let client = self.client.as_mut().ok_or("client not started")?;
        let (payload, correlation) = Self::read_reassembled(client, &config).await?;
        self.response_correlations.push(correlation);
        self.last_response_fragmented = Some(true);
        self.response_payloads.push(payload);
        Ok(())
    }

    /// Read multiple sequential responses.
    ///
    /// # Errors
    /// Returns an error if reading or deserialization fails.
    pub async fn collect_sequential_responses(&mut self, count: usize) -> TestResult {
        let client = self.client.as_mut().ok_or("client not started")?;
        for _ in 0..count {
            let response = recv_one(client).await?;
            let correlation = response.correlation_id();
            let payload = response.into_parts().into_payload();
            self.response_correlations.push(correlation);
            self.response_payloads.push(payload);
        }
        Ok(())
    }

    /// Drain the frames the client still receives after a failing server
    /// write, then join the server task.
    ///
    /// Returns the frame count, whether any frame claimed to be last, the
    /// server's write attempts, and whether the server task failed.
    ///
    /// # Errors
    /// Returns an error if reading, decoding, or joining fails.
    pub async fn observe_failed_second_write(&mut self) -> TestResult<(usize, bool, usize, bool)> {
        let (frames, saw_last) = {
            let client = self.client.as_mut().ok_or("client not started")?;
            let mut frames = 0usize;
            let mut saw_last = false;
            while let Some(item) = timeout(Duration::from_secs(2), client.next()).await? {
                let frame = item?;
                frames += 1;
                let (envelope, _) = BincodeSerializer.deserialize::<Envelope>(&frame)?;
                let payload = envelope.into_parts().into_payload();
                let (header, _fragment) = decode_fragment_payload(&payload)?
                    .ok_or("expected a fragment frame before the close")?;
                saw_last |= header.is_last_fragment();
            }
            (frames, saw_last)
        };
        let server_failed = match self.server_handle.take() {
            Some(handle) => super::super::server_guard::join_task(handle)
                .await?
                .is_err(),
            None => false,
        };
        let attempts = self
            .write_attempts
            .as_ref()
            .map_or(0, |counter| counter.load(Ordering::SeqCst));
        Ok((frames, saw_last, attempts, server_failed))
    }

    // -- low-level transport helpers ----------------------------------------

    pub(super) fn fragmentation_config(capacity: usize) -> TestResult<FragmentationConfig> {
        let message_limit = capacity
            .checked_mul(16)
            .and_then(NonZeroUsize::new)
            .ok_or("message limit overflow or zero")?;
        let config = FragmentationConfig::for_frame_budget(
            capacity,
            message_limit,
            Duration::from_millis(30),
        )
        .ok_or("frame budget must exceed fragment overhead")?;
        Ok(config)
    }

    /// Serialize each envelope and send it over `client`.
    async fn send_envelopes(
        client: &mut Framed<tokio::io::DuplexStream, LengthDelimitedCodec>,
        envelopes: &[Envelope],
    ) -> TestResult {
        let serializer = BincodeSerializer;
        for env in envelopes {
            let bytes = serializer.serialize(env)?;
            client.send(bytes::Bytes::from(bytes)).await?;
        }
        Ok(())
    }

    fn fragment_envelope(
        envelope: &Envelope,
        fragmenter: &Fragmenter,
    ) -> TestResult<Vec<Envelope>> {
        let parts = envelope.clone().into_parts();
        let id = parts.id();
        let correlation = parts.correlation_id();
        let payload = parts.into_payload();

        if payload.len() <= fragmenter.max_fragment_size().get() {
            return Ok(vec![Envelope::new(id, correlation, payload)]);
        }

        let envelopes = fragmenter
            .fragment_bytes(payload)?
            .into_iter()
            .map(|fragment| {
                let (header, frag_payload) = fragment.into_parts();
                encode_fragment_payload(header, &frag_payload)
                    .map(|encoded| Envelope::new(id, correlation, encoded))
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(envelopes)
    }

    async fn read_reassembled(
        client: &mut Framed<tokio::io::DuplexStream, LengthDelimitedCodec>,
        cfg: &FragmentationConfig,
    ) -> TestResult<(Vec<u8>, Option<u64>)> {
        let serializer = BincodeSerializer;
        let mut reassembler = Reassembler::new(
            cfg.max_message_size,
            cfg.reassembly_timeout,
            cfg.max_concurrent_partials,
            cfg.max_buffered_bytes,
        );

        let result: TestResult<(Vec<u8>, Option<u64>)> = timeout(
            Duration::from_secs(2),
            Self::reassemble_loop(client, serializer, &mut reassembler),
        )
        .await?;

        result
    }

    async fn reassemble_loop(
        client: &mut Framed<tokio::io::DuplexStream, LengthDelimitedCodec>,
        serializer: BincodeSerializer,
        reassembler: &mut Reassembler,
    ) -> TestResult<(Vec<u8>, Option<u64>)> {
        let mut correlation: Option<Option<u64>> = None;
        while let Some(frame) = client.next().await {
            let (completed, frame_correlation) =
                Self::try_reassemble_frame(&frame?, serializer, reassembler)?;
            match correlation {
                None => correlation = Some(frame_correlation),
                Some(seen) if seen != frame_correlation => {
                    return Err("frames of one reply must share a correlation identifier".into());
                }
                Some(_) => {}
            }
            if let Some(payload) = completed {
                return Ok((payload, correlation.flatten()));
            }
        }
        Err("stream ended before reassembly completed".into())
    }

    fn try_reassemble_frame(
        bytes: &bytes::BytesMut,
        serializer: BincodeSerializer,
        reassembler: &mut Reassembler,
    ) -> TestResult<(Option<Vec<u8>>, Option<u64>)> {
        let (env, _) = serializer.deserialize::<Envelope>(bytes)?;
        let correlation = env.correlation_id();
        let payload = env.into_parts().into_payload();
        // `fragment` borrows `payload`, so the unfragmented arm may only move
        // `payload` once that borrow is out of scope in the other arm.
        let completed = match decode_fragment_payload(&payload)? {
            Some((header, fragment)) => reassembler
                .push(header, fragment)?
                .map(ReassembledMessage::into_payload),
            None => Some(payload),
        };
        Ok((completed, correlation))
    }
}
