//! Temporary: parse and compile each file and report the first error.
fn main() {
    for path in std::env::args().skip(1) {
        let src = std::fs::read_to_string(&path).unwrap();
        let start = std::time::Instant::now();
        let tokens = js::lexer::tokenize(&src);
        eprintln!(
            "lex {:?} {} tokens, {} bytes/token",
            start.elapsed(),
            tokens.len(),
            std::mem::size_of::<js::lexer::Token>()
        );
        let repeat: usize = std::env::var("REPEAT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        for _ in 0..repeat {
            let _ = js::parse(&src);
        }
        let start = std::time::Instant::now();
        let res = js::parse(&src);
        let parse_time = start.elapsed();
        match res {
            Ok(program) => {
                let start = std::time::Instant::now();
                let compiled = js::bytecode::compile(&program);
                let compile_time = start.elapsed();
                match compiled {
                    Ok(_) => println!(
                        "OK    {path} ({} bytes) parse {parse_time:?} compile {compile_time:?}",
                        src.len()
                    ),
                    Err(e) => println!(
                        "CERR  {path}: {e} (unsupported={}) parse {parse_time:?}",
                        e.is_unsupported()
                    ),
                }
            }
            Err(e) => {
                let msg = e.to_string();
                let mut excerpt = String::new();
                if let (Some(line), Some(col)) = (e.line, e.column)
                    && let Some(text) = src.lines().nth(line.saturating_sub(1))
                {
                    let chars: Vec<char> = text.chars().collect();
                    let start = col.saturating_sub(60);
                    let end = (col + 40).min(chars.len());
                    if start < end {
                        excerpt = chars[start..end].iter().collect();
                    }
                }
                println!("ERR   {path}: {msg}\n      >> {excerpt}");
            }
        }
    }
}
