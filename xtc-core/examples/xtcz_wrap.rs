use std::process::exit;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("Usage: {} <input> <output>", args[0]);
        exit(2);
    }
    let input = &args[1];
    let output = &args[2];
    let data = match std::fs::read(input) {
        Ok(data) => data,
        Err(e) => {
            eprintln!("xtcz_wrap: cannot read {input}: {e}");
            exit(1);
        }
    };
    let wrapped = xtc_core::xtcz::wrap(&data);
    if let Err(e) = std::fs::write(output, wrapped) {
        eprintln!("xtcz_wrap: cannot write {output}: {e}");
        exit(1);
    }
}
