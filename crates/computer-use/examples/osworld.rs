use computer_use::Computer;

fn main() -> computer_use::Result<()> {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("usage: osworld <control-url> [vnc-host:port]");
    let computer = match args.next() {
        Some(addr) => Computer::connect_vnc(&url, &addr)?,
        None => Computer::connect_osworld(&url)?,
    };

    println!("{}", computer.describe());
    computer.screenshot()?.save("target/osworld.png")?;
    Ok(())
}
