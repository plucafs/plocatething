mod app;
mod search;

fn main() {
    rune::App::new(app::spec())
        .on_close(|s: &mut app::State, _tx: &mut rune::Tx| s.flush_settings())
        .run();
}
