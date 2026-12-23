//! Print an Argon2id PHC hash for a plaintext password.
//!
//! Usage:
//!   cargo run --example hash_password -- 'my password'
//!   echo 'my password' | cargo run --example hash_password
//!
//! Useful for seeding `deploy/authelia/config/users_database.yml` or any
//! other consumer that expects an `$argon2id$...` string.

use argon2::PasswordHasher;
use std::io::Read;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let plain = match args.next() {
        Some(arg) => arg,
        None => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
    };

    let hash = argon2::Argon2::default()
        .hash_password(plain.trim().as_bytes())
        .map_err(|e| std::io::Error::other(e.to_string()))?
        .to_string();
    println!("{hash}");
    Ok(())
}
