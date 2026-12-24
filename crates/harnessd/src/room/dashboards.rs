//! The box's dashboard supervisor, on the coordinator's process: specs under the data directory,
//! refreshed every few seconds, with a stale or orphaned page raised as a blocker for the operator.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use letibot_room::Server;

/// How often every dashboard is passed over. Publishing is rarer: on change, at most every 30 s.
const EVERY: Duration = Duration::from_secs(5);

pub fn spawn(server: Server, stop: Arc<AtomicBool>) {
    let mut env = match letibot_dash::Env::from_env() {
        Ok(env) => env,
        Err(why) => {
            eprintln!("harnessd: no dashboards on this box: {why}");
            return;
        }
    };
    env.attention = Some(Arc::new(move |owner: Option<&str>, words: &str| {
        let text = match owner {
            Some(o) => format!("{words} (owner {o})"),
            None => words.to_string(),
        };
        let _ = server.say_system_blocker("dashboard", "dashboards", &text);
    }));
    if let Err(e) = letibot_dash::spawn(env, EVERY, stop) {
        eprintln!("harnessd: the dashboard supervisor did not start: {e}");
    }
}
