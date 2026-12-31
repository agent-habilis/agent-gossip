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
    let printed = |program: &str, args: &[&str]| {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let registry = printed("/usr/sbin/ioreg", &["-r", "-d1", "-k", "product-name"]);
    let model = printed("/usr/sbin/sysctl", &["-n", "hw.model"]);
    of_mac(&registry.unwrap_or_default(), &model.unwrap_or_default())
}

#[cfg(target_os = "linux")]
fn read() -> Option<Computer> {
    of_chassis(&std::fs::read_to_string("/sys/class/dmi/id/chassis_type").ok()?)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read() -> Option<Computer> {
    None
}

/// The kind of a Mac, from the product name in what `ioreg` prints, such as
/// `"product-name" = <"Mac mini (2023)">`. An Intel Mac has no product name, and there `model`, such
/// as `MacBookPro16,1`, names the kind. A newer `model`, such as `Mac14,3`, does not.
#[cfg(any(target_os = "macos", test))]
fn of_mac(registry: &str, model: &str) -> Option<Computer> {
    let product = registry
        .lines()
        .find(|line| line.contains("\"product-name\""));
    let product = product.and_then(|line| line.split_once("<\""));
    let product = product.and_then(|(_, value)| value.split_once('"'));
    let name = product.map_or_else(|| model.trim(), |(name, _)| name);
    let starts = |start| name.starts_with(start);
    if starts("MacBook") {
        Some(Computer::Laptop)
    } else if starts("Mac mini") || starts("Macmini") || starts("Mac Studio") || starts("iMac") {
        Some(Computer::Desktop)
    } else if starts("Mac Pro") && name.contains("Rack") {
        Some(Computer::Server)
    } else if starts("Mac Pro") || starts("MacPro") {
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

    use super::{computer_kind, of_chassis, of_mac};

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
            assert_eq!(of_mac(&printed, "Mac14,3"), wanted, "{name}");
        }
    }

    #[test]
    fn an_intel_mac_with_no_product_name_tells_its_kind_by_its_model() {
        let cases = [
            ("MacBookPro16,1\n", Some(Computer::Laptop)),
            ("MacBookAir9,1", Some(Computer::Laptop)),
            ("MacBook10,1", Some(Computer::Laptop)),
            ("iMac20,1", Some(Computer::Desktop)),
            ("iMacPro1,1", Some(Computer::Desktop)),
            ("Macmini8,1", Some(Computer::Desktop)),
            ("MacPro7,1", Some(Computer::Tower)),
            ("Mac14,3", None),
            ("VirtualMac2,1", None),
            ("", None),
        ];
        for (model, wanted) in cases {
            assert_eq!(of_mac("", model), wanted, "{model:?}");
        }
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
