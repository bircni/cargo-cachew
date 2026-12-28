use std::{
    fs,
    time::{Duration, SystemTime},
};

use crate::{
    config::Config,
    store::{Local, MaxAge, now},
};

#[test]
fn gc_keeps_the_most_recently_used() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::new(dir.path().to_owned());
    for (age, key) in [(3, "old"), (2, "middle"), (1, "new")] {
        local.put(key, &vec![0; 600_000]).unwrap();
        let file = fs::File::options()
            .append(true)
            .open(local.entry_path(key))
            .unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age * 100))
            .unwrap();
    }
    local.get("old").unwrap();
    assert_eq!(local.gc(1).unwrap(), 2);
    assert!(
        local.get("old").unwrap().is_some(),
        "just used, so it must survive"
    );
    assert!(local.get("new").unwrap().is_none(), "over the limit");
}

#[test]
fn results_get_too_old() {
    let limit = |config: &str| MaxAge::new(&toml::from_str::<Config>(config).unwrap()).unwrap();
    let day = 24 * 60 * 60;
    let two_days = limit("[cache]\nmax-age-days = 2\n");
    assert!(!two_days.is_over(now() - 2 * day + 60), "a minute is left");
    assert!(two_days.is_over(now() - 2 * day), "two days are over");
    assert!(!two_days.is_over(now() + day), "clocks can differ");
    assert!(!limit("").is_over(0), "there is no limit by default");
}
