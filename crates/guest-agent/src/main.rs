//! `sekivm-agent --port <vsock port> --control <socket> [--signing <socket>]`: see the library.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use sekimore_vm_guest_agent::{listen, Config};
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (port, control, signing) = match args[..] {
        ["--port", p, "--control", c] => (p.parse().ok(), c, None),
        ["--port", p, "--control", c, "--signing", s] => (p.parse().ok(), c, Some(s.into())),
        _ => (None, "", None),
    };
    let Some(port) = port else {
        eprintln!(
            "usage: sekivm-agent --port <vsock port> --control <socket> [--signing <socket>]"
        );
        return std::process::ExitCode::from(2);
    };
    let e = listen(
        port,
        Config {
            incus: "incus".into(),
            control: control.into(),
            files: "/run/sekivm/gateway".into(),
            hook: "/usr/local/lib/sekivm/gateway-in.sh".into(),
            signing,
        },
    );
    eprintln!("sekivm-agent: vsock port {port}: {e}");
    std::process::ExitCode::FAILURE
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("sekivm-agent runs in the zone VM (Linux)");
    std::process::exit(2);
}
