use crate::harness::Hub;

/// `~/notes` is the same hub folder even when the homes differ.
#[test]
fn tilde_notes_match_across_homes() {
    let hub = Hub::start();
    let mut desktop = hub.client("desktop", "~/sync");
    let mut laptop = hub.client("laptop", "~/sync");
    hub.start_clients(&mut [&mut desktop, &mut laptop]);
    let notes = laptop.home.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("same.txt"), "from-laptop\n").unwrap();
    laptop.run(&["add", "~/notes"]);
    desktop.run(&["add", "~/notes"]);
    let arrived = desktop.home.join("notes/same.txt");
    hub.wait(
        "the desktop did not get the laptop file",
        &[&desktop, &laptop],
        || std::fs::read_to_string(&arrived).is_ok_and(|text| text == "from-laptop\n"),
    );
    std::fs::write(desktop.home.join("notes/back.txt"), "desktop\n").unwrap();
    hub.wait(
        "the laptop did not get the desktop file",
        &[&desktop, &laptop],
        || std::fs::read_to_string(notes.join("back.txt")).is_ok_and(|text| text == "desktop\n"),
    );
}
