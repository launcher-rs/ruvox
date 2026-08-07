fn main() {
    #[cfg(target_os = "windows")]
    {
        let icon = std::path::Path::new("assets/icon_app.ico");
        let mut res = winresource::WindowsResource::new();

        if icon.exists() {
            res.set_icon(icon.to_str().unwrap());
        }
        res.set("FileDescription", "record_rs 录音工具");
        res.set("ProductName", "record_rs");
        if let Err(e) = res.compile() {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    }
}