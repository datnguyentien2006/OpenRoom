//! A 10 ms periodic wake-up probe, for the M2 ring-depth experiment's
//! scheduling control.
//!
//! It asks one question: is this host's 10 ms timer accurate enough that a
//! wake-up late by 10-20 ms is rare? The client's device callback starves when
//! the media thread is descheduled past the ring's lead, so a late wake-up here
//! is a plausible cause of a device underrun there. Every wake-up late by more
//! than 5 ms is printed with its wall-clock time, so the log can be aligned
//! with the client's own `ZR_DEVICE_TRACE=1` underrun timestamps.
//!
//!   cargo run --release -- 20 > /tmp/sched-idle.log
//!
//! Zero dependencies on purpose: it must build and run while a measurement is
//! in progress without pulling anything from the network.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TICK: Duration = Duration::from_millis(10);

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn main() {
    let minutes: f64 = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(20.0);
    let until = TICK.mul_f64(minutes * 60.0 * 100.0);

    let start = Instant::now();
    let start_unix = unix_ms();
    println!("sched-probe start unix_ms={start_unix} minutes={minutes} tick_ms=10");

    let mut over5 = 0u64;
    let mut over10 = 0u64;
    let mut over20 = 0u64;
    let mut ticks = 0u64;
    let mut next = start + TICK;
    let mut minute = 0u64;
    let mut minute_mark = start + Duration::from_secs(60);

    while start.elapsed() < until {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        let now = Instant::now();
        let late = now.saturating_duration_since(next);
        ticks += 1;
        let late_ms = late.as_millis();
        if late_ms > 5 {
            over5 += 1;
            if late_ms > 10 {
                over10 += 1;
            }
            if late_ms > 20 {
                over20 += 1;
            }
            println!("late late_ms={late_ms} tick={ticks} unix_ms={}", unix_ms());
        }
        // Do not accumulate the backlog after a stall: skip the missed slots.
        while next <= now {
            next += TICK;
        }
        if now >= minute_mark {
            minute += 1;
            println!(
                "minute={minute} ticks={ticks} over5={over5} over10={over10} over20={over20}"
            );
            minute_mark += Duration::from_secs(60);
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "sched-probe done seconds={elapsed:.1} ticks={ticks} late_over_5ms={over5} \
late_over_10ms={over10} late_over_20ms={over20}"
    );
    println!(
        "sched-probe rate_per_min over5={:.2} over10={:.2} over20={:.2}",
        over5 as f64 / elapsed * 60.0,
        over10 as f64 / elapsed * 60.0,
        over20 as f64 / elapsed * 60.0
    );
}
