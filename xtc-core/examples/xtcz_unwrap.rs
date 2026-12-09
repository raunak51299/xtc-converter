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
            eprintln!("xtcz_unwrap: cannot read {input}: {e}");
            exit(1);
        }
    };
    let unwrapped = match xtc_core::xtcz::unwrap(&data) {
        Ok(unwrapped) => unwrapped,
        Err(e) => {
            eprintln!("xtcz_unwrap: {e}");
            exit(1);
        }
    };
    if let Err(e) = std::fs::write(output, unwrapped) {
        eprintln!("xtcz_unwrap: cannot write {output}: {e}");
        exit(1);
    }
}
