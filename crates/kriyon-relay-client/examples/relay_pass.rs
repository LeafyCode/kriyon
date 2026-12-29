//! A test device for our relay, for a developer timing remote access through
//! it (`speed_probe`, `dev_host`). Never part of the app.
//!
//! ```sh
//! KRIYON_RELAY_API=<API base> KRIYON_RELAY_TOKEN=<access token> \
//!   cargo run -p kriyon-relay-client --example relay_pass -- new <name> <platform>
//! KRIYON_RELAY_API=… KRIYON_RELAY_TOKEN=… \
//!   cargo run -p kriyon-relay-client --example relay_pass -- remove <device id>
//! ```
//!
//! `new` makes a fresh device key, registers it under the signed-in account
//! and gets its pass. It prints them as `NAME=value` lines, for the shell that
//! starts the probe or the dev host: `KRIYON_DEV_SECRET`, `KRIYON_RELAY_URL`,
//! `KRIYON_RELAY_PASS` and `KRIYON_RELAY_DEVICE` (the id `remove` takes). A
//! refused pass removes the device again. `status` lists the account's
//! subscription and devices.
//! The secret and the pass are credentials: keep them out of files. A
//! package holds only so many devices (10 today) and a person may add 30 new ones a
//! day, so remove each one after the run. Removing a device also ends the
//! sign-in it last used, so the token may need replacing after a `remove`.

use kriyon_relay_client::api::{RelayApi, DESKTOP_CLIENT_ID};
use kriyon_remote::message::hex;
use kriyon_remote_link::endpoint::{generate_secret_key, public_id};

fn env(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            eprintln!("{name} is not set");
            std::process::exit(2);
        })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let api = RelayApi::new(&env("KRIYON_RELAY_API"), DESKTOP_CLIENT_ID)
        .expect("an API client")
        .signed_in(&env("KRIYON_RELAY_TOKEN"));
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["new", name, platform] => {
            let secret = generate_secret_key();
            let key = hex(&public_id(&secret));
            let device = api
                .register(&key, name, platform)
                .await
                .unwrap_or_else(|e| panic!("register: {e:?}"));
            let pass = match api.pass(&key).await {
                Ok(pass) => pass,
                Err(e) => {
                    // No pass, no use: the account's devices stay as they were.
                    let _ = api.remove_device(&device.device_id).await;
                    eprintln!("pass refused: {e:?}");
                    std::process::exit(1);
                }
            };
            println!("KRIYON_DEV_SECRET={}", hex(&secret));
            println!("KRIYON_RELAY_URL={}", pass.relay_url);
            println!("KRIYON_RELAY_PASS={}", pass.pass);
            println!("KRIYON_RELAY_DEVICE={}", device.device_id);
        }
        ["status"] => {
            let status = api
                .status()
                .await
                .unwrap_or_else(|e| panic!("status: {e:?}"));
            println!("subscription: {:?}", status.subscription);
            for device in status.devices {
                println!(
                    "device {} {} ({})",
                    device.device_id, device.name, device.platform
                );
            }
        }
        ["remove", id] => api
            .remove_device(id)
            .await
            .unwrap_or_else(|e| panic!("remove: {e:?}")),
        _ => {
            eprintln!("usage: relay_pass new <name> <platform> | status | remove <device id>");
            std::process::exit(2);
        }
    }
}
