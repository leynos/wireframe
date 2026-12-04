//! Verifies that the length-prefix setters are unavailable once the builder
//! frames with a codec other than `ClientCodecConfig`.

use wireframe::{client::WireframeClientBuilder, codec::examples::MysqlFrameCodec};

fn main() {
    let _ = WireframeClientBuilder::new()
        .with_codec(MysqlFrameCodec::new(4096))
        .max_frame_length(2048);
}
