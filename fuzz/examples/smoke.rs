use playback_fuzz::exercise;

const SEEDS: &[&[u8]] = &[
    include_bytes!("../../tests/fixtures/pcm.wav"),
    include_bytes!("../../tests/fixtures/planar.y4m"),
];

struct Random(u64);

impl Random {
    fn index(&mut self, upper: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % upper as u64) as usize
    }
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .map(|argument| argument.parse::<usize>().expect("expected iteration count"))
        .unwrap_or(4096);
    let mut random = Random(0xba84_fe6b_59fc_2d13);

    for seed in SEEDS {
        exercise(seed);
    }
    for _ in 0..iterations {
        let mut data = SEEDS[random.index(SEEDS.len())].to_vec();
        let offset = random.index(data.len());
        match random.index(4) {
            0 => data[offset] ^= 1u8 << random.index(8),
            1 => data[offset] = random.index(256) as u8,
            2 => data.truncate(offset),
            _ => data.insert(offset, random.index(256) as u8),
        }
        exercise(&data);
    }
    println!(
        "Processed {iterations} mutations of {} fixtures.",
        SEEDS.len()
    );
}
