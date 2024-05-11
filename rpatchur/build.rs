#[cfg(windows)]
fn main() {
    let mut res = winres::WindowsResource::new();
    res.set_icon("resources/app.ico");
    res.compile().unwrap();
}

#[cfg(unix)]
fn main() {}
