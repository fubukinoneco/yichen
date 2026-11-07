use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};

use sysinfo::Networks;

pub fn local_interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    let networks = Networks::new_with_refreshed_list();
    networks
        .values()
        .flat_map(|network| network.ip_networks())
        .filter_map(|network| match network.addr {
            IpAddr::V4(address) => Some(address),
            IpAddr::V6(_) => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
