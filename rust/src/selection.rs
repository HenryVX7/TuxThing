use tuxthing::model::Player;

#[derive(Clone, Default, PartialEq)]
pub struct Selection {
    entries: Vec<(Player, u64)>,
    sequence: u64,
    pub pinned: Option<String>,
}

fn eligible(player: &Player) -> bool {
    !player.title.is_empty() || !player.artist.is_empty()
}

impl Selection {
    pub fn update(&mut self, players: Vec<Player>) {
        self.entries
            .retain(|(p, _)| players.iter().any(|next| next.id == p.id));
        if self
            .pinned
            .as_ref()
            .is_some_and(|id| !players.iter().any(|p| &p.id == id))
        {
            self.pinned = None;
        }
        for mut player in players {
            player.shorten_texts();
            let index = self.entries.iter().position(|(p, _)| p.id == player.id);
            let mut seq = index.map_or(0, |i| self.entries[i].1);
            if player.status == "Playing"
                && index.is_none_or(|i| self.entries[i].0.status != "Playing")
            {
                self.sequence += 1;
                seq = self.sequence;
                if self.pinned.as_ref() != Some(&player.id) {
                    self.pinned = None;
                }
            }
            match index {
                Some(i) => {
                    player.keep_position(&self.entries[i].0);
                    self.entries[i] = (player, seq);
                }
                None => self.entries.push((player, seq)),
            }
        }
    }

    pub fn listed(&self) -> impl Iterator<Item = &Player> {
        self.entries
            .iter()
            .map(|(p, _)| p)
            .filter(|p| eligible(p) || self.pinned.as_ref() == Some(&p.id))
    }

    pub fn current(&self) -> Option<&Player> {
        if let Some(id) = &self.pinned {
            return self.listed().find(|p| &p.id == id);
        }
        self.entries
            .iter()
            .rev()
            .filter(|(p, _)| eligible(p))
            .max_by_key(|(_, seq)| *seq)
            .map(|(p, _)| p)
    }

    pub fn cycle(&mut self) {
        let ids: Vec<_> = self
            .listed()
            .filter(|p| eligible(p))
            .map(|p| p.id.clone())
            .collect();
        self.pinned = if ids.len() > 1 {
            let next = self
                .current()
                .and_then(|p| ids.iter().position(|id| id == &p.id))
                .map_or(0, |i| (i + 1) % ids.len());
            Some(ids[next].clone())
        } else {
            None
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(id: &str, status: &str) -> Player {
        Player {
            id: id.into(),
            title: id.into(),
            status: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn cycles_in_discovery_order_and_follows_new_playback() {
        let mut s = Selection::default();
        let a = player("a", "Playing");
        let b = player("b", "Paused");
        s.update(vec![a.clone(), b.clone(), Player::default()]);
        s.cycle();
        s.update(vec![b.clone(), a]);
        assert_eq!(s.current(), Some(&b));
        s.update(vec![player("a", "Paused"), b.clone()]);
        s.update(vec![player("a", "Playing"), b.clone()]);
        assert_eq!(s.current().unwrap().id, "a");
        assert!(s.pinned.is_none());
        s.cycle();
        s.update(vec![player("a", "Paused")]);
        assert!(s.pinned.is_none());
    }
}
