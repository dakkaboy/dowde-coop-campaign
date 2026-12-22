use std::path::Path;

pub const FLAG_KEEP: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct World {
    pub version: u32,
    pub owners: Vec<u32>,
    pub flags: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldDelta {
    pub base: u32,
    pub version: u32,
    pub changes: Vec<(u32, u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    NoWorld,
    NoWriter,
    Version,
    Territory,
    Owner,
    Duplicate,
    Empty,
    Apply,
    Conflict,
}

impl Reject {
    pub fn tag(&self) -> &'static str {
        match self {
            Reject::NoWorld => "no_world",
            Reject::NoWriter => "not_writer",
            Reject::Version => "version",
            Reject::Territory => "territory",
            Reject::Owner => "owner",
            Reject::Duplicate => "duplicate",
            Reject::Empty => "empty",
            Reject::Apply => "apply",
            Reject::Conflict => "conflict",
        }
    }
}

impl World {
    pub fn from_cmp(cmp: &[u8], version: u32) -> Option<World> {
        let owners = crate::metamap::territory_owners(cmp)?;
        let flags = crate::metamap::territory_flags(cmp)?;
        if owners.len() != flags.len() || owners.is_empty() {
            return None;
        }
        Some(World { version, owners, flags })
    }

    pub fn len(&self) -> usize {
        self.owners.len()
    }

    pub fn owner_of(&self, terr: usize) -> Option<u32> {
        self.owners.get(terr).copied()
    }

    pub fn apply_checked(&self, delta: &WorldDelta) -> Result<World, Reject> {
        if delta.base != self.version {
            return Err(Reject::Version);
        }
        if delta.version != self.base_next() {
            return Err(Reject::Version);
        }
        if delta.changes.is_empty() {
            return Err(Reject::Empty);
        }
        let mut next = self.clone();
        let mut seen: Vec<u32> = Vec::with_capacity(delta.changes.len());
        for &(terr, owner, flag) in &delta.changes {
            let t = terr as usize;
            if t >= next.owners.len() {
                return Err(Reject::Territory);
            }
            if owner == 0 {
                return Err(Reject::Owner);
            }
            if seen.contains(&terr) {
                return Err(Reject::Duplicate);
            }
            seen.push(terr);
            next.owners[t] = owner;
            if flag != FLAG_KEEP {
                next.flags[t] = flag;
            }
        }
        next.version = delta.version;
        Ok(next)
    }

    fn base_next(&self) -> u32 {
        self.version.wrapping_add(1)
    }
}

pub fn world_delta(prev_owners: &[u32], prev_flags: &[u32], cur_owners: &[u32], cur_flags: &[u32]) -> Vec<(u32, u32, u32)> {
    if prev_owners.len() != cur_owners.len() || prev_flags.len() != prev_owners.len() || cur_flags.len() != cur_owners.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for t in 0..cur_owners.len() {
        if prev_owners[t] != cur_owners[t] || prev_flags[t] != cur_flags[t] {
            out.push((t as u32, cur_owners[t], cur_flags[t]));
        }
    }
    out
}

pub fn local_delta(local_owners: &[u32], local_flags: &[u32], world: &World, race: u32) -> Vec<(u32, u32, u32)> {
    if race == 0 || local_owners.len() != world.owners.len() || local_flags.len() != world.flags.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for t in 0..local_owners.len() {
        if local_owners[t] == race && (world.owners[t] != race || world.flags[t] != local_flags[t]) {
            out.push((t as u32, race, local_flags[t]));
        }
    }
    out
}

pub fn init_world(host_owners: &[u32], host_flags: &[u32], host_race: u32, client_owners: &[u32], client_flags: &[u32], client_race: u32) -> Result<World, Reject> {
    if host_race == 0 || client_race == 0 || host_race == client_race {
        return Err(Reject::NoWriter);
    }
    let n = host_owners.len();
    if n == 0 || host_flags.len() != n || client_owners.len() != n || client_flags.len() != n {
        return Err(Reject::Territory);
    }
    if !host_owners.contains(&host_race) {
        return Err(Reject::NoWriter);
    }
    let mut owners = host_owners.to_vec();
    let mut flags = host_flags.to_vec();
    let mut claimed = false;
    for t in 0..n {
        if client_owners[t] == client_race {
            if host_owners[t] == host_race {
                return Err(Reject::Conflict);
            }
            owners[t] = client_race;
            flags[t] = client_flags[t];
            claimed = true;
        }
    }
    if !claimed {
        return Err(Reject::Empty);
    }
    Ok(World { version: 0, owners, flags })
}

pub fn pull_delta(local_owners: &[u32], local_flags: &[u32], world: &World, race: u32) -> Vec<(u32, u32, u32)> {
    if race == 0 || local_owners.len() != world.owners.len() || local_flags.len() != world.flags.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for t in 0..local_owners.len() {
        if local_owners[t] != race && (local_owners[t] != world.owners[t] || local_flags[t] != world.flags[t]) {
            out.push((t as u32, world.owners[t], world.flags[t]));
        }
    }
    out
}

pub fn list_text(v: &[u32]) -> String {
    join_u32(v)
}

pub fn arbitrate(world: &mut World, base: u32, race: u32, changes: &[(u32, u32, u32)]) -> Result<WorldDelta, Reject> {
    if race == 0 {
        return Err(Reject::NoWriter);
    }
    if base != world.version {
        return Err(Reject::Version);
    }
    if changes.is_empty() {
        return Err(Reject::Empty);
    }
    let mut next = world.clone();
    let mut seen: Vec<u32> = Vec::with_capacity(changes.len());
    for &(terr, owner, flag) in changes {
        let t = terr as usize;
        if t >= next.owners.len() {
            return Err(Reject::Territory);
        }
        if owner == 0 {
            return Err(Reject::Owner);
        }
        if owner != race {
            return Err(Reject::NoWriter);
        }
        if seen.contains(&terr) {
            return Err(Reject::Duplicate);
        }
        seen.push(terr);
        next.owners[t] = owner;
        if flag != FLAG_KEEP {
            next.flags[t] = flag;
        }
    }
    let delta = WorldDelta { base, version: base.wrapping_add(1), changes: changes.to_vec() };
    next.version = delta.version;
    *world = next;
    Ok(delta)
}

pub fn apply_delta_to_cmp(cmp: &mut [u8], delta: &WorldDelta) -> Result<usize, Reject> {
    let mut n = 0usize;
    for &(terr, owner, flag) in &delta.changes {
        if owner == 0 {
            return Err(Reject::Owner);
        }
        if !crate::metamap::set_territory_owner(cmp, terr as usize, owner) {
            return Err(Reject::Territory);
        }
        if flag != FLAG_KEEP && !crate::metamap::set_territory_flag(cmp, terr as usize, flag) {
            return Err(Reject::Territory);
        }
        n += 1;
    }
    Ok(n)
}

pub fn encode_changes(changes: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + changes.len() * 12);
    out.extend_from_slice(&(changes.len() as u32).to_le_bytes());
    for &(terr, owner, flag) in changes {
        out.extend_from_slice(&terr.to_le_bytes());
        out.extend_from_slice(&owner.to_le_bytes());
        out.extend_from_slice(&flag.to_le_bytes());
    }
    out
}

pub fn decode_changes(payload: &[u8]) -> Option<Vec<(u32, u32, u32)>> {
    if payload.len() < 4 {
        return None;
    }
    let n = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    if payload.len() != 4 + n * 12 || n > 4096 {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let o = 4 + i * 12;
        let terr = u32::from_le_bytes([payload[o], payload[o + 1], payload[o + 2], payload[o + 3]]);
        let owner = u32::from_le_bytes([payload[o + 4], payload[o + 5], payload[o + 6], payload[o + 7]]);
        let flag = u32::from_le_bytes([payload[o + 8], payload[o + 9], payload[o + 10], payload[o + 11]]);
        out.push((terr, owner, flag));
    }
    Some(out)
}

pub fn encode_world_payload(owners: &[u32], flags: &[u32]) -> Vec<u8> {
    let n = owners.len().min(flags.len());
    let mut out = Vec::with_capacity(4 + n * 8);
    out.extend_from_slice(&(n as u32).to_le_bytes());
    for i in 0..n {
        out.extend_from_slice(&owners[i].to_le_bytes());
        out.extend_from_slice(&flags[i].to_le_bytes());
    }
    out
}

pub fn decode_world_payload(payload: &[u8]) -> Option<(Vec<u32>, Vec<u32>)> {
    if payload.len() < 4 {
        return None;
    }
    let n = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    if payload.len() != 4 + n * 8 || n == 0 || n > 4096 {
        return None;
    }
    let mut owners = Vec::with_capacity(n);
    let mut flags = Vec::with_capacity(n);
    for i in 0..n {
        let o = 4 + i * 8;
        owners.push(u32::from_le_bytes([payload[o], payload[o + 1], payload[o + 2], payload[o + 3]]));
        flags.push(u32::from_le_bytes([payload[o + 4], payload[o + 5], payload[o + 6], payload[o + 7]]));
    }
    Some((owners, flags))
}

fn join_u32(v: &[u32]) -> String {
    let parts: Vec<String> = v.iter().map(|x| x.to_string()).collect();
    parts.join(",")
}

fn parse_u32_list(s: &str) -> Option<Vec<u32>> {
    let s = s.trim();
    if s.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for p in s.split(',') {
        out.push(p.trim().parse::<u32>().ok()?);
    }
    Some(out)
}

pub fn format_world(world: &World) -> String {
    format!(
        "version={}\nowners={}\nflags={}\n",
        world.version,
        join_u32(&world.owners),
        join_u32(&world.flags)
    )
}

pub fn parse_world(text: &str) -> Option<World> {
    let mut version: Option<u32> = None;
    let mut owners: Option<Vec<u32>> = None;
    let mut flags: Option<Vec<u32>> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("version=") {
            version = v.trim().parse::<u32>().ok();
        } else if let Some(v) = line.strip_prefix("owners=") {
            owners = parse_u32_list(v);
        } else if let Some(v) = line.strip_prefix("flags=") {
            flags = parse_u32_list(v);
        }
    }
    let (version, owners, flags) = (version?, owners?, flags?);
    if owners.is_empty() || owners.len() != flags.len() {
        return None;
    }
    Some(World { version, owners, flags })
}

pub fn format_delta(delta: &WorldDelta) -> String {
    let mut parts = Vec::with_capacity(delta.changes.len());
    for &(terr, owner, flag) in &delta.changes {
        parts.push(format!("{}:{}:{}", terr, owner, flag));
    }
    format!("base={}\nversion={}\nchanges={}\n", delta.base, delta.version, parts.join(";"))
}

pub fn parse_delta(text: &str) -> Option<WorldDelta> {
    let mut base: Option<u32> = None;
    let mut version: Option<u32> = None;
    let mut changes: Option<Vec<(u32, u32, u32)>> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("base=") {
            base = v.trim().parse::<u32>().ok();
        } else if let Some(v) = line.strip_prefix("version=") {
            version = v.trim().parse::<u32>().ok();
        } else if let Some(v) = line.strip_prefix("changes=") {
            let v = v.trim();
            let mut out = Vec::new();
            if !v.is_empty() {
                for item in v.split(';') {
                    let f: Vec<&str> = item.split(':').collect();
                    if f.len() != 3 {
                        return None;
                    }
                    out.push((f[0].trim().parse::<u32>().ok()?, f[1].trim().parse::<u32>().ok()?, f[2].trim().parse::<u32>().ok()?));
                }
            }
            changes = Some(out);
        }
    }
    Some(WorldDelta { base: base?, version: version?, changes: changes? })
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> bool {
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, bytes).is_err() {
        return false;
    }
    for _ in 0..40 {
        if std::fs::rename(&tmp, path).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const A2: &str = r"D:\Dev\AgentWork\scratch\dow-coop\A2_patched.cmp";
    const A7: &str = r"D:\Dev\AgentWork\scratch\dow-coop\A7_ss_new.cmp";

    #[test]
    fn delta_and_arbitrate() {
        let mut w = World { version: 0, owners: vec![1, 2, 3, 0], flags: vec![10, 4, 3, 0] };
        let prev_o = w.owners.clone();
        let prev_f = w.flags.clone();
        assert!(world_delta(&prev_o, &prev_f, &prev_o, &prev_f).is_empty());
        let cur_o = vec![1, 2, 5, 0];
        let cur_f = vec![10, 4, 3, 0];
        let ch = world_delta(&prev_o, &prev_f, &cur_o, &cur_f);
        assert_eq!(ch, vec![(2, 5, 3)]);
        assert_eq!(arbitrate(&mut w, 0, 3, &ch), Err(Reject::NoWriter));
        assert_eq!(arbitrate(&mut w, 1, 5, &ch), Err(Reject::Version));
        assert_eq!(arbitrate(&mut w, 0, 5, &[(9, 5, FLAG_KEEP)]), Err(Reject::Territory));
        assert_eq!(arbitrate(&mut w, 0, 5, &[(2, 5, FLAG_KEEP), (2, 5, FLAG_KEEP)]), Err(Reject::Duplicate));
        assert_eq!(arbitrate(&mut w, 0, 0, &ch), Err(Reject::NoWriter));
        let d = arbitrate(&mut w, 0, 5, &[(2, 5, FLAG_KEEP), (3, 5, 7)]).unwrap();
        assert_eq!(d, WorldDelta { base: 0, version: 1, changes: vec![(2, 5, FLAG_KEEP), (3, 5, 7)] });
        assert_eq!(w.version, 1);
        assert_eq!(w.owners, vec![1, 2, 5, 5]);
        assert_eq!(w.flags, vec![10, 4, 3, 7]);
        assert_eq!(arbitrate(&mut w, 0, 4, &[(1, 4, 4)]), Err(Reject::Version));
        assert_eq!(arbitrate(&mut w, 1, 5, &[(2, 4, FLAG_KEEP)]), Err(Reject::NoWriter));
        assert!(arbitrate(&mut w, 1, 5, &[(3, 5, 2)]).is_ok());
        assert_eq!(w.version, 2);
        assert_eq!(w.flags[3], 2);
    }

    #[test]
    fn delta_codec_and_text() {
        let d = WorldDelta { base: 4, version: 5, changes: vec![(1, 3, FLAG_KEEP), (7, 3, 10)] };
        let p = encode_changes(&d.changes);
        assert_eq!(decode_changes(&p).unwrap(), d.changes);
        assert!(decode_changes(&p[..p.len() - 1]).is_none());
        assert_eq!(parse_delta(&format_delta(&d)).unwrap(), d);
        let w = World { version: 9, owners: vec![1, 2, 3], flags: vec![10, 4, 3] };
        assert_eq!(parse_world(&format_world(&w)).unwrap(), w);
        let wp = encode_world_payload(&w.owners, &w.flags);
        assert_eq!(decode_world_payload(&wp).unwrap(), (w.owners.clone(), w.flags.clone()));
    }

    #[test]
    fn init_world_and_pull() {
        let ho = vec![1u32, 1, 6, 5, 6, 6, 7, 7, 5, 2, 5, 7, 3, 2, 5, 7, 3, 2, 5, 3, 2, 5, 5, 5, 2];
        let hf = vec![10u32, 4, 3, 6, 4, 6, 10, 8, 3, 10, 1, 7, 6, 4, 7, 5, 10, 7, 10, 3, 4, 3, 4, 10, 3];
        let mut co = ho.clone();
        let mut cf = hf.clone();
        co[0] = 8;
        co[1] = 8;
        cf[0] = 7;
        cf[1] = 5;
        let w = init_world(&ho, &hf, 5, &co, &cf, 8).unwrap();
        assert_eq!(w.version, 0);
        assert_eq!(w.owners[0], 8);
        assert_eq!(w.owners[1], 8);
        assert_eq!(w.flags[0], 7);
        assert_eq!(w.flags[1], 5);
        assert_eq!(&w.owners[2..], &ho[2..]);
        assert_eq!(&w.flags[2..], &hf[2..]);
        assert_eq!(init_world(&ho, &hf, 5, &ho, &hf, 5), Err(Reject::NoWriter));
        assert_eq!(init_world(&ho, &hf, 5, &ho, &hf, 0), Err(Reject::NoWriter));
        assert_eq!(init_world(&ho, &hf, 0, &co, &cf, 8), Err(Reject::NoWriter));
        let mut bad = ho.clone();
        bad[3] = 8;
        bad[0] = 8;
        assert_eq!(init_world(&ho, &hf, 5, &bad, &hf, 8), Err(Reject::Conflict));
        let none = ho.clone();
        assert_eq!(init_world(&ho, &hf, 5, &none, &hf, 8), Err(Reject::Empty));
        assert_eq!(init_world(&ho, &hf, 5, &co[..3], &cf[..3], 8), Err(Reject::Territory));
        let ph = pull_delta(&ho, &hf, &w, 5);
        assert_eq!(ph, vec![(0u32, 8u32, 7u32), (1, 8, 5)]);
        let pc = pull_delta(&co, &cf, &w, 8);
        assert!(pc.is_empty());
        let mut c2o = co.clone();
        c2o[5] = 4;
        let pc2 = pull_delta(&c2o, &cf, &w, 8);
        assert_eq!(pc2, vec![(5u32, ho[5], hf[5])]);
        let pc3 = pull_delta(&c2o, &cf, &w, 5);
        assert_eq!(pc3, vec![(5u32, ho[5], hf[5])]);
        assert!(pull_delta(&ho, &hf, &w, 0).is_empty());
    }

    #[test]
    fn local_delta_only_own_race() {
        let world = World { version: 3, owners: vec![1, 2, 3, 2, 5], flags: vec![10, 4, 3, 6, 7] };
        assert!(local_delta(&world.owners, &world.flags, &world, 3).is_empty());
        let lo = vec![1, 3, 3, 2, 5];
        let lf = vec![10, 9, 3, 6, 7];
        assert_eq!(local_delta(&lo, &lf, &world, 3), vec![(1u32, 3u32, 9u32)]);
        assert_eq!(local_delta(&lo, &lf, &world, 2), vec![]);
        let lo2 = vec![1, 2, 3, 2, 4];
        let lf2 = vec![10, 4, 3, 6, 7];
        assert_eq!(local_delta(&lo2, &lf2, &world, 4), vec![(4u32, 4u32, 7u32)]);
        let lf3 = vec![10, 4, 3, 6, 8];
        assert_eq!(local_delta(&world.owners, &lf3, &world, 5), vec![(4u32, 5u32, 8u32)]);
        assert!(local_delta(&lo, &lf, &world, 0).is_empty());
        assert!(local_delta(&lo[..3], &lf[..3], &world, 3).is_empty());
    }

    #[test]
    fn apply_to_real_cmp() {
        let mut cmp = match std::fs::read(A2) {
            Ok(b) => b,
            Err(_) => return,
        };
        let before = World::from_cmp(&cmp, 0).unwrap();
        assert_eq!(before.len(), 25);
        let d = WorldDelta { base: 0, version: 1, changes: vec![(0, 8, 10), (1, 8, FLAG_KEEP), (2, 8, 3)] };
        let n = apply_delta_to_cmp(&mut cmp, &d).unwrap();
        assert_eq!(n, 3);
        let after = World::from_cmp(&cmp, 1).unwrap();
        assert_eq!(after.owners[0], 8);
        assert_eq!(after.owners[1], 8);
        assert_eq!(after.owners[2], 8);
        assert_eq!(after.flags[1], before.flags[1]);
        assert_eq!(after.flags[2], 3);
        assert_eq!(after, World::from_cmp(&cmp, 1).unwrap());
        assert_eq!(after, before.apply_checked(&d).unwrap());
        let other: Vec<usize> = (3..after.len()).collect();
        for t in other {
            assert_eq!(after.owners[t], before.owners[t]);
        }
    }

    #[test]
    fn apply_to_ss_cmp() {
        let mut cmp = match std::fs::read(A7) {
            Ok(b) => b,
            Err(_) => return,
        };
        let before = World::from_cmp(&cmp, 0).unwrap();
        assert_eq!(before.len(), 31);
        let d = WorldDelta { base: 0, version: 1, changes: vec![(5, 2, FLAG_KEEP), (6, 2, 9)] };
        apply_delta_to_cmp(&mut cmp, &d).unwrap();
        let after = World::from_cmp(&cmp, 1).unwrap();
        assert_eq!(after.owners[5], 2);
        assert_eq!(after.flags[5], before.flags[5]);
        assert_eq!(after.flags[6], 9);
        assert_eq!(after, before.apply_checked(&d).unwrap());
    }
}
