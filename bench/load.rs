//! 產生請求：load <位址> <路徑> <同時幾個> <秒數> [Cookie]。只用標準程式庫，用 rustc 直接編譯。
//!
//! 每個請求都開新的連線，和 Nginx 預設連到後端的方式相同；gunicorn 的 sync worker 本來也不保留連線。
//! 輸出一行：成功數 失敗數 每秒 平均ms p50 p95 p99 回應大小

use std::{
    env,
    io::{Read, Write},
    net::TcpStream,
    thread,
    time::{Duration, Instant},
};

fn ask(address: &str, request: &[u8], buffer: &mut Vec<u8>) -> Option<usize> {
    let mut stream = TcpStream::connect(address).ok()?;
    stream.set_nodelay(true).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
    stream.write_all(request).ok()?;
    buffer.clear();
    stream.read_to_end(buffer).ok()?;
    let start = buffer.windows(4).position(|bytes| bytes == b"\r\n\r\n")? + 4;
    buffer.get(9..12).filter(|status| *status == b"200").map(|_| buffer.len() - start)
}

fn main() {
    let arguments: Vec<String> = env::args().collect();
    let (address, path) = (arguments[1].clone(), &arguments[2]);
    let (people, seconds): (usize, f64) = (arguments[3].parse().unwrap(), arguments[4].parse().unwrap());
    let cookie = arguments.get(5).map_or(String::new(), |cookie| format!("Cookie: {cookie}\r\n"));
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: */*\r\n{cookie}Connection: close\r\n\r\n");
    let start = Instant::now();
    let until = start + Duration::from_secs_f64(seconds);
    let workers: Vec<_> = (0..people)
        .map(|_| {
            let (address, request) = (address.clone(), request.clone());
            thread::spawn(move || {
                let (mut times, mut failed, mut size, mut buffer) = (Vec::new(), 0, 0, Vec::new());
                while Instant::now() < until {
                    let began = Instant::now();
                    match ask(&address, request.as_bytes(), &mut buffer) {
                        Some(length) => {
                            times.push(began.elapsed().as_secs_f64() * 1000.0);
                            size = length;
                        }
                        None => failed += 1,
                    }
                }
                (times, failed, size)
            })
        })
        .collect();
    let (mut times, mut failed, mut size) = (Vec::new(), 0, 0);
    for worker in workers {
        let (more, wrong, length) = worker.join().unwrap();
        times.extend(more);
        failed += wrong;
        size = size.max(length);
    }
    let elapsed = start.elapsed().as_secs_f64();
    times.sort_by(f64::total_cmp);
    let at = |part: f64| times.get(((times.len() as f64 * part) as usize).min(times.len().saturating_sub(1))).copied().unwrap_or(0.0);
    let mean = times.iter().sum::<f64>() / times.len().max(1) as f64;
    println!("{} {failed} {:.1} {mean:.3} {:.3} {:.3} {:.3} {size}", times.len(), times.len() as f64 / elapsed, at(0.5), at(0.95), at(0.99));
}
