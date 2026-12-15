//! A downstream handler can compose and match the follow-up variant.

use wireframe::response::Response;

fn main() {
    let composed: Response<u8, ()> = Response::Single(1).with_follow_ups([2, 3]);
    match composed {
        Response::WithFollowUps { reply, follow_ups } => {
            let _ = (reply, follow_ups);
        }
        _ => {}
    }
}