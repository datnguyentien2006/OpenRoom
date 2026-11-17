//! The smallest possible proof that a freshly built Windows executable runs.

fn greeting() -> String {
    format!("hello from {} {}", std::env::consts::OS, std::env::consts::ARCH)
}

fn main() {
    println!("{}", greeting());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_greeting_names_the_platform() {
        let greeting = greeting();
        assert!(greeting.starts_with("hello from "), "{greeting}");
        assert!(
            greeting.contains(std::env::consts::ARCH),
            "{greeting} should name {}",
            std::env::consts::ARCH
        );
    }
}