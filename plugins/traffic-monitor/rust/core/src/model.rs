/// Upload and download byte counts for one aggregation bucket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bytes {
    pub up: i64,
    pub down: i64,
}

impl Bytes {
    pub const fn total(self) -> i64 {
        self.up + self.down
    }
}
