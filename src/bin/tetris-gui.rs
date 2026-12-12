//! The game in a window instead of a terminal. Build it with `cargo run --features gui --bin
//! tetris-gui`.

use anyhow::Result;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use tetris_rs::config::GameConfig;
use tetris_rs::game::Game;
use tetris_rs::gui;
use tetris_rs::high_scores::HighScores;
use tetris_rs::shared_screen::SharedScreen;

fn main() -> Result<()> {
    let config_path = PathBuf::from("tetris_config.json");
    let config = GameConfig::load_or_default(&config_path)?;
    let scores_path = PathBuf::from("tetris_scores.json");
    let scores = HighScores::load_or_default(&scores_path)?;

    let screen = SharedScreen::new();
    let (keys, events) = mpsc::channel();
    let game_screen = screen.clone();
    // The window must run on the main thread, so the game gets its own.
    thread::spawn(move || {
        let result = Game::in_window(
            config,
            config_path,
            scores,
            scores_path,
            game_screen.clone(),
            events,
        )
        .and_then(|mut game| {
            let result = game.run();
            for warning in game.take_warnings() {
                eprintln!("Warning: {warning}");
            }
            result
        });
        // Reported here because closing the window may end the program without returning.
        if let Err(error) = result {
            eprintln!("Error: {error:#}");
        }
        game_screen.finish();
    });

    gui::run(screen, keys);
    Ok(())
}
