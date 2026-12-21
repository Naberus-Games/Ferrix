//! Windowed frame diagnostics. Resolve into disjoint GPU slots and map once
//! after the final presentation, never while measuring a frame.
use std::time::Instant;
use wgpu::{Device, Queue};

pub const FRAMES: u32 = 600;
pub const WARMUP: u64 = 120;

struct Gpu {
    queries: Vec<wgpu::QuerySet>,
    results: wgpu::Buffer,
    passes: Vec<&'static str>,
}

pub struct Profile {
    gpu: Option<Gpu>,
    cpu: Vec<[f64; 4]>,
}

// Each complete block of 384 frames ends on a 256-byte resolve boundary.
const BLOCK: u32 = 384;
impl Profile {
    pub fn stride(&self) -> u32 {
        self.gpu.as_ref().map_or(0, |g| {
            u32::try_from(g.passes.len() * 2).expect("five passes")
        })
    }
    pub fn new(device: &Device, mut passes: Vec<&'static str>, scale: bool) -> Self {
        let gpu = device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
            .then(|| {
                if scale {
                    passes.push("upscale");
                }
                let total = FRAMES * u32::try_from(passes.len() * 2).expect("five passes");
                let sets = FRAMES.div_ceil(BLOCK);
                let queries = (0..sets)
                    .map(|block| {
                        device.create_query_set(&wgpu::QuerySetDescriptor {
                            label: Some("Frame timings"),
                            ty: wgpu::QueryType::Timestamp,
                            count: (FRAMES - block * BLOCK).min(BLOCK) * (total / FRAMES),
                        })
                    })
                    .collect();
                let results = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Frame timestamps"),
                    size: u64::from(total) * 8,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                Gpu {
                    queries,
                    results,
                    passes,
                }
            });
        Self {
            gpu,
            cpu: Vec::with_capacity(FRAMES as usize),
        }
    }

    pub fn reset(&mut self) {
        self.cpu.clear();
    }

    pub fn queries(&self) -> Option<(&wgpu::QuerySet, u32)> {
        self.gpu.as_ref().map(|g| {
            let per_set = BLOCK as usize;
            let set = &g.queries[self.cpu.len() / per_set];
            (
                set,
                u32::try_from(self.cpu.len() % per_set).expect("600 frames")
                    * u32::try_from(g.passes.len() * 2).expect("five passes"),
            )
        })
    }

    pub fn record(&mut self, start: Instant, acquired: Instant, submitted: Instant) {
        let now = Instant::now();
        self.cpu.push(
            [
                0.,
                (acquired - start).as_secs_f64(),
                (submitted - acquired).as_secs_f64(),
                (now - submitted).as_secs_f64(),
            ]
            .map(|v| v * 1000.),
        );
    }

    pub fn report(
        &mut self,
        device: &Device,
        queue: &Queue,
        intervals: &[f64],
    ) -> super::Result<()> {
        for (row, interval) in self.cpu.iter_mut().zip(intervals) {
            row[0] = (interval - row[1..].iter().sum::<f64>()).max(0.);
        }
        let slow = slowest(intervals);

        for (i, name) in ["event gap", "acquire", "encode + submit", "present"]
            .iter()
            .enumerate()
        {
            stats(
                "CPU",
                name,
                self.cpu.iter().map(|s| Some(s[i])).collect(),
                &slow,
            );
        }
        let Some(gpu) = &self.gpu else {
            println!("GPU timestamps unavailable");
            return Ok(());
        };
        // Metal may still be writing the final fragment counter at presentation.
        // Wait only after all measured intervals have been recorded.
        device.poll(wgpu::PollType::wait_indefinitely())?;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Timing readback"),
            size: gpu.results.size(),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let mut offset = 0;
        for set in &gpu.queries {
            encoder.resolve_query_set(set, 0..set.count(), &gpu.results, offset);
            offset += u64::from(set.count()) * 8;
        }
        encoder.copy_buffer_to_buffer(&gpu.results, 0, &buffer, 0, gpu.results.size());
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |res| {
            let _ = tx.send(res);
        });
        device.poll(wgpu::PollType::wait_indefinitely())?;
        rx.recv()??;
        let bytes = buffer.slice(..).get_mapped_range()?;

        let period = f64::from(queue.get_timestamp_period());
        for (i, name) in gpu.passes.iter().enumerate() {
            let times = bytes
                .chunks_exact(gpu.passes.len() * 16)
                .map(|row| {
                    let pair = &row[i * 16..][..16];
                    let start = u64::from_le_bytes(pair[..8].try_into().ok()?);
                    let end = u64::from_le_bytes(pair[8..].try_into().ok()?);
                    #[allow(clippy::cast_precision_loss)]
                    (start != 0 && end > start && end != u64::MAX)
                        .then(|| (end - start) as f64 * period / 1e6)
                })
                .collect();
            stats("GPU", name, times, &slow);
        }
        Ok(())
    }
}

fn slowest(intervals: &[f64]) -> Vec<usize> {
    let mut indices: Vec<_> = (0..intervals.len()).collect();
    indices.sort_unstable_by(|&a, &b| intervals[b].total_cmp(&intervals[a]));
    indices.truncate(intervals.len().div_ceil(100));
    indices
}

fn stats(kind: &str, name: &str, samples: Vec<Option<f64>>, slow: &[usize]) {
    let tail: Option<f64> = slow.iter().map(|&i| samples[i]).sum();
    let tail = tail.map_or_else(
        || "unavailable".to_string(),
        |total| {
            format!(
                "{:.3} ms",
                total / f64::from(u32::try_from(slow.len()).expect("six frames"))
            )
        },
    );
    let mut times: Vec<_> = samples.into_iter().flatten().collect();

    if times.is_empty() {
        println!("{kind} {name} unavailable");
        return;
    }
    times.sort_unstable_by(f64::total_cmp);
    let n = times.len();
    let avg = times.iter().sum::<f64>() / f64::from(u32::try_from(n).expect("600 samples"));
    let p99 = times[(99 * n).div_ceil(100) - 1];
    println!(
        "{kind} {name} | avg {avg:.3} ms | p99 {p99:.3} ms | slowest 1% avg {tail} | {n} samples"
    );
}

#[test]
fn tail_uses_frame_indices_in_descending_order() {
    let mut times = vec![8.; 600];
    for i in 1..=6_u16 {
        times[usize::from(i) * 37] += f64::from(i);
    }
    assert_eq!(slowest(&times), [222, 185, 148, 111, 74, 37]);
}
