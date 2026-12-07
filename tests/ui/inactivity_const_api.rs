//! Verifies the inactivity configuration API in const contexts.

use std::time::Duration;

use wireframe::{
    app::WireframeApp,
    inactivity::{ActivityRule, InactivityConfig},
};

const fn configure_app(app: WireframeApp, config: InactivityConfig) -> WireframeApp {
    app.inactivity(config)
}

const fn tune(config: InactivityConfig) -> (InactivityConfig, Duration, ActivityRule) {
    let manual = config.rearm_on(ActivityRule::Manual);
    (manual, manual.period(), manual.activity_rule())
}

fn main() {
    let _ = (configure_app, tune);
}
