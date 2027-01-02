//! Two alternatives cannot share a discriminant.
wireframe::wire_layout! {
    struct Body for () { value: u8 => big(1) }
}
wireframe::wire_choice! {
    enum Ambiguous for (), inline() {
        First(Body) = 3,
        Second(Body) = 3,
    }
}

fn main() {}
