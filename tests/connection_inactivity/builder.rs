//! The deadline survives the builder calls that rebuild the application.
//!
//! `with_codec` and `serializer` return a new application value, and each
//! copies the configuration across by hand. A field left behind would silently
//! disable the deadline for any application that configures it first.

use rstest::rstest;
use wireframe::{
    codec::LengthDelimitedFrameCodec,
    inactivity::InactivityConfig,
    serializer::BincodeSerializer,
};
use wireframe_testing::TestResult;

use crate::{
    fallible_check_equal::check_equal,
    inactivity_support::{Connection, InactivityApp, PERIOD},
};

/// A builder call that returns a rebuilt application.
#[derive(Clone, Copy, Debug)]
enum Rebuild {
    /// Replace the frame codec.
    Codec,
    /// Replace the serializer.
    Serializer,
}

impl Rebuild {
    /// Apply this rebuild to an application that already has a deadline.
    fn apply(self, app: InactivityApp) -> InactivityApp {
        match self {
            Self::Codec => app.with_codec(LengthDelimitedFrameCodec::new(1024)),
            Self::Serializer => app.serializer(BincodeSerializer),
        }
    }
}

#[rstest]
#[case::replacing_the_codec(Rebuild::Codec)]
#[case::replacing_the_serializer(Rebuild::Serializer)]
#[tokio::test(start_paused = true)]
async fn a_deadline_configured_before_a_rebuild_still_expires(
    #[case] rebuild: Rebuild,
) -> TestResult {
    let configured = InactivityApp::new()?.inactivity(InactivityConfig::new(PERIOD));
    let connection = Connection::start(rebuild.apply(configured)).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            let (_received, closed_at) = peer.read_until_closed().await?;

            Ok(check_equal(&closed_at, &PERIOD, "closed at")?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}
