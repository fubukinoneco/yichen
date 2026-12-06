fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--worker-build-info")) {
        println!("{}", serde_json::to_string(&yichen_file_worker::FileWorkerBuildInfo::current())
            .expect("fixed build information"));
        return;
    }
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--native-worker")) {
        std::process::exit(64);
    }
    if yichen_file_worker::run_native_worker().is_err() {
        std::process::exit(70);
    }
}
