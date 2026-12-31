//! A borrowed body cannot be moved into a static task.
wireframe::wire_layout! {
    struct Borrowed<'a> for () {
        length: u8 => big(1),
        data: &'a [u8] => bytes(length),
    }
}

fn enqueue<T: Send + 'static>(_: T) {}

fn dispatch(value: Borrowed<'_>) { enqueue(value); }

fn main() {}
