//! The LEDs and the battery of a controller as their sysfs class folders show them.

/// A file under `/sys/class`: its path there, what it holds and whether it is written to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct File {
    pub path: String,
    pub text: String,
    pub writable: bool,
}

/// What a battery reports; `level` is the word of `capacity_level` for the ones that do not
/// count percents.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Battery {
    pub status: &'static str,
    pub capacity: Option<u8>,
    pub level: Option<&'static str>,
}

/// One LED; `multi` is the intensity of each color of a multicolor one.
pub struct Led {
    pub name: String,
    pub brightness: u8,
    pub max: u8,
    pub multi: Option<[u8; 3]>,
}

impl Led {
    pub fn files(&self) -> Vec<File> {
        let file = |name: &str, text: String, writable| File {
            path: format!("leds/{}/{name}", self.name),
            text,
            writable,
        };
        let mut files = vec![
            file("brightness", format!("{}\n", self.brightness), true),
            file("max_brightness", format!("{}\n", self.max), false),
        ];
        if let Some([r, g, b]) = self.multi {
            files.push(file("multi_index", "red green blue\n".into(), false));
            files.push(file("multi_intensity", format!("{r} {g} {b}\n"), true));
        }
        files
    }
}

impl Battery {
    /// The folder of the `power_supply` class.
    pub fn files(&self, name: &str) -> Vec<File> {
        let mut values = vec![("type", "Battery".to_string())];
        values.push(("status", self.status.into()));
        values.push(("present", "1".into()));
        values.extend(self.capacity.map(|c| ("capacity", c.to_string())));
        values.extend(self.level.map(|l| ("capacity_level", l.to_string())));
        values.push(("scope", "Device".into()));
        let mut uevent = format!("POWER_SUPPLY_NAME={name}\n");
        for (key, value) in &values {
            let key = key.to_ascii_uppercase();
            uevent.push_str(&format!("POWER_SUPPLY_{key}={value}\n"));
        }
        values
            .into_iter()
            .map(|(file, value)| (file, format!("{value}\n")))
            .chain([("uevent", uevent)])
            .map(|(file, text)| File {
                path: format!("power_supply/{name}/{file}"),
                text,
                writable: false,
            })
            .collect()
    }
}
