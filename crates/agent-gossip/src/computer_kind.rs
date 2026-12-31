use std::sync::OnceLock;

use agent_gossip_topology::topology::Computer;

/// The kind of this computer, when the system tells it. It is read 1 time in the life of the
/// process.
pub(crate) fn computer_kind() -> Option<Computer> {
    static KIND: OnceLock<Option<Computer>> = OnceLock::new();
    *KIND.get_or_init(read)
}

#[cfg(target_os = "macos")]
fn read() -> Option<Computer> {
    // `hw.model` is such as `Mac14,3`, which does not tell the kind.
    let output = std::process::Command::new("/usr/sbin/ioreg")
        .args(["-r", "-d1", "-k", "product-name"])
        .output()
        .ok()?;
    of_registry(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "linux")]
fn read() -> Option<Computer> {
    of_chassis(&std::fs::read_to_string("/sys/class/dmi/id/chassis_type").ok()?)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read() -> Option<Computer> {
    None
}

/// The kind in what `ioreg` prints, such as `"product-name" = <"Mac mini (2023)">`.
#[cfg(any(target_os = "macos", test))]
fn of_registry(printed: &str) -> Option<Computer> {
    let line = printed
        .lines()
        .find(|line| line.contains("\"product-name\""))?;
    let (_, value) = line.split_once("<\"")?;
    let (name, _) = value.split_once('"')?;
    let starts = |start| name.starts_with(start);
    if starts("MacBook") {
        Some(Computer::Laptop)
    } else if starts("Mac mini") || starts("Mac Studio") || starts("iMac") {
        Some(Computer::Desktop)
    } else if starts("Mac Pro") && name.contains("Rack") {
        Some(Computer::Server)
    } else if starts("Mac Pro") {
        Some(Computer::Tower)
    } else {
        None
    }
}

/// The kind of a chassis type of SMBIOS, as DMI gives it.
#[cfg(any(target_os = "linux", test))]
fn of_chassis(printed: &str) -> Option<Computer> {
    let chassis: u8 = printed.trim().parse().ok()?;
    match chassis {
        8..=10 | 14 | 31 | 32 => Some(Computer::Laptop),
        3..=5 | 13 | 15 | 24 | 35 | 36 => Some(Computer::Desktop),
        6 | 7 => Some(Computer::Tower),
        17 | 23 | 25 | 28 | 29 => Some(Computer::Server),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use agent_gossip_topology::topology::Computer;

    use super::{computer_kind, of_chassis, of_registry};

    #[test]
    fn the_product_name_of_a_mac_tells_its_kind() {
        let cases = [
            ("MacBook Pro (16-inch, 2023)", Some(Computer::Laptop)),
            ("MacBook Air (M2, 2022)", Some(Computer::Laptop)),
            ("Mac mini (2023)", Some(Computer::Desktop)),
            ("Mac Studio (2023)", Some(Computer::Desktop)),
            ("iMac (24-inch, 2023)", Some(Computer::Desktop)),
            ("Mac Pro (2023)", Some(Computer::Tower)),
            ("Mac Pro (Rack, 2023)", Some(Computer::Server)),
            ("Apple Virtual Machine 1", None),
        ];
        for (name, wanted) in cases {
            let printed = format!("+-o product\n  {{\n  \"product-name\" = <\"{name}\">\n  }}\n");
            assert_eq!(of_registry(&printed), wanted, "{name}");
        }
        assert_eq!(of_registry(""), None, "an Intel Mac has no product node");
    }

    #[test]
    fn the_chassis_type_of_dmi_tells_the_kind() {
        let cases = [
            ("3\n", Some(Computer::Desktop)),
            ("7\n", Some(Computer::Tower)),
            ("10\n", Some(Computer::Laptop)),
            ("23\n", Some(Computer::Server)),
            // Other, and unknown.
            ("1\n", None),
            ("2\n", None),
            ("", None),
        ];
        for (printed, wanted) in cases {
            assert_eq!(of_chassis(printed), wanted, "{printed:?}");
        }
    }

    #[test]
    fn a_read_of_this_computer_does_not_fail() {
        assert_eq!(computer_kind(), computer_kind(), "one read is kept");
    }
}
