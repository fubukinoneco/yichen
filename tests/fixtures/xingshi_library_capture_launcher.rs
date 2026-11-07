use std::process::{Command, Stdio};

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let option = |name: &str| arguments.windows(2).find(|pair| pair[0] == name).map(|pair| pair[1].clone()).expect("fixture option");
    let mut child = Command::new(option("--fixture-python"))
        .arg(option("--fixture-script"))
        .args(&arguments)
        .stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit())
        .spawn().expect("synthetic Python owner");
    std::process::exit(child.wait().expect("fixture child exit").code().unwrap_or(1));
}
