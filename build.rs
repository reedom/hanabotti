use std::path::Path;

/// The page is built by Vite and embedded with `include_str!`.
fn main() {
    println!("cargo:rerun-if-changed=web/dist");
    for file in ["index.html", "app.js", "style.css"] {
        if !Path::new("web/dist").join(file).exists() {
            println!("cargo:warning=web/dist/{file} is missing. Run: pnpm --dir web install && pnpm --dir web build");
            std::process::exit(1);
        }
    }
}
