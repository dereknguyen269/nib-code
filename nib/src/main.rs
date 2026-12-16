use std::path::PathBuf;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = match args.next() {
        Some(a) if a == "-h" || a == "--help" => {
            println!("usage: nib [FILE|FOLDER]\n\nOpen a file or workspace folder, or resume the last session.");
            return;
        }
        Some(a) => Some(PathBuf::from(a)),
        None => None,
    };
    if let Err(e) = nib_ui::run(path) {
        eprintln!("nib: {e}");
        std::process::exit(1);
    }
}
