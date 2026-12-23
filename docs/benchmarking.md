# Benchmarking

TauriCord publishes only measured numbers, with methodology, and
labels what was *not* measured.

## TCPR overhead (measured)

Reproduce with:

```bash
cargo run --release --example tcpr-bench -p tauricord-proxy-client
```

Methodology: everything runs on loopback in one process — a TCP/UDP
echo server stands in for Discord infrastructure, the proxy server
and the SOCKS5 bridge run exactly as in production, and the same
echo workload is measured direct vs. through the TCPR tunnel. This
isolates protocol + encryption overhead from WAN latency, which
depends on where the user's VPS is. Release build
(`opt-level=3`, fat LTO).

| Measurement (loopback, release build) | Result |
|---|---|
| TCPR connect + Noise handshake + Hello + Ping/Pong (median of 20) | 0.49 ms |
| TCP echo RTT 256 B, direct (median / p95 of 200) | 0.023 ms / 0.053 ms |
| TCP echo RTT 256 B, through TCPR tunnel (median / p95 of 200) | 0.079 ms / 0.100 ms |
| TCP echo throughput 32 MiB, direct | 1849.5 MiB/s |
| TCP echo throughput 32 MiB, through TCPR tunnel | 132.8 MiB/s |
| UDP echo RTT through TCPR tunnel | not measured (this environment forbids UDP sockets) |

Environment for the numbers above: Linux x86_64 container,
4 vCPUs visible (1.5 CPU share), Rust release build. Absolute
loopback numbers will differ on other hardware; the *delta*
between direct and tunneled is the meaningful figure.

Note: the benchmark environment forbids UDP sockets entirely
(even loopback), so UDP RTT could not be measured there. The UDP
path is covered by unit tests and by the end-to-end test on
platforms that permit UDP (`cargo test -p tauricord-proxy-client`).

## Desktop startup / RAM / CPU (not measured here)

Cold/warm startup, idle/active RAM, and CPU comparisons against
the official Discord desktop client require a Windows machine with
WebView2 and a real Discord session. They were **not** measured in
the build environment used for the 1.0 artifacts, so no numbers
are claimed. To measure on your machine:

1. Cold start: clear the WebView profile (Performance page), time
   from launching TauriCord to Discord being interactive.
2. Warm start: quit and relaunch without clearing; repeat 5 times,
   take the median.
3. RAM/CPU: Task Manager → Details, sum `tauricord.exe` +
   `msedgewebview2.exe` child processes, idle for 5 minutes and
   while messaging in a busy channel.
4. Compare with the official Discord client under the same
   account, channels, and network.

The in-app Performance page reports binary size, WebView cache
size, uptime, and tunnel traffic from real local state.
