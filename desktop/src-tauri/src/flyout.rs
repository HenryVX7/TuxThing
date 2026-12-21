#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
    fn right(self) -> i32 {
        self.x + self.width
    }

    fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub fn centre(self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    fn contains(self, (x, y): (i32, i32)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    fn overlaps(self, other: Area) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Bottom,
    Top,
    Left,
    Right,
}

struct Side {
    edge: Edge,
    distance: i32,
    icon_outside_work: bool,
    work_inset: bool,
}

pub fn taskbar_edge(icon: Area, monitor: Area, work: Area) -> Edge {
    let (x, y) = icon.centre();
    let sides = [
        Side {
            edge: Edge::Bottom,
            distance: monitor.bottom() - y,
            icon_outside_work: y >= work.bottom(),
            work_inset: work.bottom() < monitor.bottom(),
        },
        Side {
            edge: Edge::Top,
            distance: y - monitor.y,
            icon_outside_work: y < work.y,
            work_inset: work.y > monitor.y,
        },
        Side {
            edge: Edge::Left,
            distance: x - monitor.x,
            icon_outside_work: x < work.x,
            work_inset: work.x > monitor.x,
        },
        Side {
            edge: Edge::Right,
            distance: monitor.right() - x,
            icon_outside_work: x >= work.right(),
            work_inset: work.right() < monitor.right(),
        },
    ];
    let nearest = |keep: fn(&Side) -> bool| {
        sides
            .iter()
            .filter(|side| keep(side))
            .min_by_key(|side| side.distance)
            .map(|side| side.edge)
    };
    nearest(|side| side.icon_outside_work)
        .or_else(|| nearest(|side| side.work_inset))
        .or_else(|| nearest(|_| true))
        .unwrap_or(Edge::Bottom)
}

pub fn beside_taskbar(work: Area, monitor: Area, taskbar: Area, edge: Edge) -> Area {
    if !monitor.contains(taskbar.centre()) {
        return work;
    }
    let (mut left, mut top, mut right, mut bottom) = (work.x, work.y, work.right(), work.bottom());
    match edge {
        Edge::Bottom => bottom = bottom.min(monitor.bottom() - taskbar.height),
        Edge::Top => top = top.max(monitor.y + taskbar.height),
        Edge::Left => left = left.max(monitor.x + taskbar.width),
        Edge::Right => right = right.min(monitor.right() - taskbar.width),
    }
    Area {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    }
}

fn clamp(value: i32, low: i32, high: i32) -> i32 {
    value.min(high).max(low)
}

fn inside(work: Area, (x, y): (i32, i32), (width, height): (i32, i32), gap: i32) -> (i32, i32) {
    (
        clamp(x, work.x + gap, work.right() - width - gap),
        clamp(y, work.y + gap, work.bottom() - height - gap),
    )
}

pub fn place(
    icon: Area,
    panel: Option<Area>,
    monitor: Area,
    work: Area,
    size: (i32, i32),
    gap: i32,
) -> (i32, i32) {
    let edge = taskbar_edge(icon, monitor, work);
    let usual = against_taskbar(icon, edge, monitor, work, size, gap);
    let keep_clear = panel
        .filter(|panel| panel.contains(icon.centre()))
        .unwrap_or(icon);
    let (width, height) = size;
    let flyout = Area {
        x: usual.0,
        y: usual.1,
        width,
        height,
    };
    if !flyout.overlaps(keep_clear) {
        return usual;
    }
    beside(keep_clear, edge, usual, work, size, gap).unwrap_or(usual)
}

fn beside(
    keep_clear: Area,
    edge: Edge,
    (x, y): (i32, i32),
    work: Area,
    (width, height): (i32, i32),
    gap: i32,
) -> Option<(i32, i32)> {
    let fits = |start: i32, length: i32, low: i32, high: i32| {
        (start >= low + gap && start + length <= high - gap).then_some(start)
    };
    match edge {
        Edge::Bottom | Edge::Top => {
            let before = keep_clear.x - gap - width;
            let after = keep_clear.right() + gap;
            fits(before, width, work.x, work.right())
                .or_else(|| fits(after, width, work.x, work.right()))
                .map(|x| (x, y))
        }
        Edge::Left | Edge::Right => {
            let before = keep_clear.y - gap - height;
            let after = keep_clear.bottom() + gap;
            fits(before, height, work.y, work.bottom())
                .or_else(|| fits(after, height, work.y, work.bottom()))
                .map(|y| (x, y))
        }
    }
}

fn against_taskbar(
    icon: Area,
    edge: Edge,
    monitor: Area,
    work: Area,
    size: (i32, i32),
    gap: i32,
) -> (i32, i32) {
    let (width, height) = size;
    let (x, y) = icon.centre();
    let along_x = x - width / 2;
    let along_y = y - height / 2;
    let spot = match edge {
        Edge::Bottom => {
            let line = if work.bottom() < monitor.bottom() {
                work.bottom()
            } else {
                icon.y
            };
            (along_x, line - height - gap)
        }
        Edge::Top => {
            let line = if work.y > monitor.y {
                work.y
            } else {
                icon.bottom()
            };
            (along_x, line + gap)
        }
        Edge::Left => {
            let line = if work.x > monitor.x {
                work.x
            } else {
                icon.right()
            };
            (line + gap, along_y)
        }
        Edge::Right => {
            let line = if work.right() < monitor.right() {
                work.right()
            } else {
                icon.x
            };
            (line - width - gap, along_y)
        }
    };
    inside(work, spot, size, gap)
}

pub fn corner(work: Area, size: (i32, i32), gap: i32) -> (i32, i32) {
    inside(work, (work.right(), work.bottom()), size, gap)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    fn scaled(scale: f64) -> ((i32, i32), i32) {
        let at = |value: f64| (value * scale).round() as i32;
        ((at(360.0), at(420.0)), at(12.0))
    }

    #[test]
    fn sits_above_a_bottom_taskbar_at_each_scale() {
        for (scale, taskbar, icon_size) in [(1.0, 48, 24), (1.25, 60, 30), (1.5, 72, 36)] {
            let monitor = area(0, 0, 1920, 1080);
            let work = area(0, 0, 1920, 1080 - taskbar);
            let icon = area(1500, 1080 - taskbar + 6, icon_size, icon_size);
            let (size, gap) = scaled(scale);
            let (x, y) = place(icon, None, monitor, work, size, gap);
            assert_eq!(taskbar_edge(icon, monitor, work), Edge::Bottom);
            assert_eq!(y + size.1 + gap, work.bottom(), "scale {scale}");
            assert_eq!(x + size.0 / 2, icon.centre().0, "scale {scale}");
        }
    }

    #[test]
    fn stays_in_the_work_area_near_the_corner() {
        let monitor = area(0, 0, 1920, 1080);
        let work = area(0, 0, 1920, 1032);
        let icon = area(1880, 1040, 24, 24);
        let (size, gap) = scaled(1.0);
        assert_eq!(
            place(icon, None, monitor, work, size, gap),
            (1920 - 360 - 12, 1032 - 420 - 12)
        );
    }

    #[test]
    fn follows_a_top_taskbar() {
        let monitor = area(0, 0, 2560, 1440);
        let work = area(0, 60, 2560, 1380);
        let icon = area(2400, 15, 30, 30);
        let (size, gap) = scaled(1.25);
        let (x, y) = place(icon, None, monitor, work, size, gap);
        assert_eq!(taskbar_edge(icon, monitor, work), Edge::Top);
        assert_eq!(y, 60 + gap);
        assert_eq!(x, 2560 - size.0 - gap);
    }

    #[test]
    fn follows_side_taskbars() {
        let monitor = area(0, 0, 1920, 1080);
        let (size, gap) = scaled(1.0);

        let left_work = area(62, 0, 1858, 1080);
        let left_icon = area(19, 400, 24, 24);
        let (x, y) = place(left_icon, None, monitor, left_work, size, gap);
        assert_eq!(taskbar_edge(left_icon, monitor, left_work), Edge::Left);
        assert_eq!(x, 62 + gap);
        assert_eq!(y + size.1 / 2, left_icon.centre().1);

        let right_work = area(0, 0, 1858, 1080);
        let right_icon = area(1877, 1040, 24, 24);
        let (x, y) = place(right_icon, None, monitor, right_work, size, gap);
        assert_eq!(taskbar_edge(right_icon, monitor, right_work), Edge::Right);
        assert_eq!(x + size.0 + gap, 1858);
        assert_eq!(y, 1080 - size.1 - gap);
    }

    #[test]
    fn uses_the_second_monitor_coordinates() {
        let monitor = area(-2880, 200, 2880, 1620);
        let work = area(-2880, 200, 2880, 1548);
        let icon = area(-600, 1760, 36, 36);
        let (size, gap) = scaled(1.5);
        let (x, y) = place(icon, None, monitor, work, size, gap);
        assert_eq!(y + size.1 + gap, 1748);
        assert_eq!(x + size.0 / 2, icon.centre().0);
        assert!(x >= monitor.x && x + size.0 <= monitor.x + monitor.width);
    }

    #[test]
    fn infers_an_auto_hidden_taskbar_from_the_nearest_edge() {
        let monitor = area(0, 0, 1920, 1080);
        let (size, gap) = scaled(1.0);

        let bottom_icon = area(1500, 1044, 24, 24);
        let (_, y) = place(bottom_icon, None, monitor, monitor, size, gap);
        assert_eq!(taskbar_edge(bottom_icon, monitor, monitor), Edge::Bottom);
        assert_eq!(y, 1044 - size.1 - gap);

        let right_icon = area(1880, 500, 24, 24);
        let (x, _) = place(right_icon, None, monitor, monitor, size, gap);
        assert_eq!(taskbar_edge(right_icon, monitor, monitor), Edge::Right);
        assert_eq!(x, 1880 - size.0 - gap);
    }

    #[test]
    fn prefers_the_taskbar_side_for_an_icon_in_the_overflow() {
        let monitor = area(0, 0, 1920, 1080);
        let work = area(0, 0, 1920, 1032);
        let icon = area(1700, 960, 24, 24);
        let (size, gap) = scaled(1.0);
        assert_eq!(taskbar_edge(icon, monitor, work), Edge::Bottom);
        let (_, y) = place(icon, None, monitor, work, size, gap);
        assert_eq!(y, 1032 - size.1 - gap);
    }

    #[test]
    fn an_auto_hidden_taskbar_still_sets_the_line_for_the_overflow() {
        let monitor = area(0, 0, 2560, 1440);
        let icon = area(2261, 1224, 52, 52);
        let (size, gap) = scaled(1.0);
        for (edge, taskbar, expected) in [
            (Edge::Bottom, area(0, 1400, 2560, 40), (0, 0, 2560, 1400)),
            (Edge::Top, area(0, 0, 2560, 40), (0, 40, 2560, 1400)),
            (Edge::Left, area(0, 0, 62, 1440), (62, 0, 2498, 1440)),
            (Edge::Right, area(2498, 0, 62, 1440), (0, 0, 2498, 1440)),
        ] {
            let (x, y, width, height) = expected;
            let work = beside_taskbar(monitor, monitor, taskbar, edge);
            assert_eq!(work, area(x, y, width, height));
            assert_eq!(taskbar_edge(icon, monitor, work), edge);
        }
        let work = beside_taskbar(monitor, monitor, area(0, 1400, 2560, 40), Edge::Bottom);
        assert_eq!(
            place(icon, None, monitor, work, size, gap).1,
            1400 - 420 - gap
        );
    }

    #[test]
    fn a_taskbar_on_another_monitor_changes_nothing() {
        let monitor = area(2560, 0, 1080, 1920);
        let taskbar = area(0, 1400, 2560, 40);
        assert_eq!(
            beside_taskbar(monitor, monitor, taskbar, Edge::Bottom),
            monitor
        );
    }

    #[test]
    fn falls_back_to_the_work_area_corner() {
        let work = area(0, 0, 2560, 1380);
        let (size, gap) = scaled(1.25);
        assert_eq!(
            corner(work, size, gap),
            (2560 - size.0 - gap, 1380 - size.1 - gap)
        );
    }

    #[test]
    fn moves_beside_an_overflow_icon_above_a_bottom_taskbar() {
        let monitor = area(0, 0, 1920, 1080);
        let work = area(0, 0, 1920, 1032);
        let (size, gap) = scaled(1.0);

        let icon = area(1700, 990, 24, 24);
        let (x, y) = place(icon, None, monitor, work, size, gap);
        assert_eq!(y + size.1 + gap, work.bottom());
        assert_eq!(x + size.0 + gap, icon.x);

        let near_right = area(1880, 990, 24, 24);
        let (x, y) = place(near_right, None, monitor, work, size, gap);
        assert_eq!(y + size.1 + gap, work.bottom());
        assert_eq!(x + size.0 + gap, near_right.x);

        let near_left = area(100, 990, 24, 24);
        let (x, y) = place(near_left, None, monitor, work, size, gap);
        assert_eq!(y + size.1 + gap, work.bottom());
        assert_eq!(x, near_left.x + near_left.width + gap);
    }

    #[test]
    fn moves_beside_an_overflow_icon_below_a_top_taskbar() {
        let monitor = area(0, 0, 2560, 1440);
        let work = area(0, 60, 2560, 1380);
        let icon = area(2300, 70, 30, 30);
        let (size, gap) = scaled(1.25);
        let (x, y) = place(icon, None, monitor, work, size, gap);
        assert_eq!(taskbar_edge(icon, monitor, work), Edge::Top);
        assert_eq!(y, 60 + gap);
        assert_eq!(x + size.0 + gap, icon.x);
    }

    #[test]
    fn moves_above_or_below_an_overflow_icon_by_a_side_taskbar() {
        let monitor = area(0, 0, 1920, 1080);
        let (size, gap) = scaled(1.0);

        let left_work = area(62, 0, 1858, 1080);
        let left_icon = area(80, 900, 24, 24);
        let (x, y) = place(left_icon, None, monitor, left_work, size, gap);
        assert_eq!(taskbar_edge(left_icon, monitor, left_work), Edge::Left);
        assert_eq!(x, 62 + gap);
        assert_eq!(y + size.1 + gap, left_icon.y);

        let right_work = area(0, 0, 1858, 1080);
        let right_icon = area(1820, 100, 24, 24);
        let (x, y) = place(right_icon, None, monitor, right_work, size, gap);
        assert_eq!(taskbar_edge(right_icon, monitor, right_work), Edge::Right);
        assert_eq!(x + size.0 + gap, 1858);
        assert_eq!(y, right_icon.y + right_icon.height + gap);
    }

    #[test]
    fn moves_beside_an_overflow_icon_on_a_second_monitor_at_150_percent() {
        let monitor = area(-2880, 200, 2880, 1620);
        let work = area(-2880, 200, 2880, 1548);
        let icon = area(-300, 1650, 36, 36);
        let (size, gap) = scaled(1.5);
        let (x, y) = place(icon, None, monitor, work, size, gap);
        assert_eq!(y + size.1 + gap, 1748);
        assert_eq!(x + size.0 + gap, icon.x);
        assert!(x >= work.x + gap);
    }

    #[test]
    fn clears_the_whole_overflow_panel_when_it_holds_the_icon() {
        let monitor = area(0, 0, 1920, 1080);
        let work = area(0, 0, 1920, 1032);
        let icon = area(1700, 990, 24, 24);
        let (size, gap) = scaled(1.0);

        let panel = area(1640, 960, 160, 64);
        let (x, y) = place(icon, Some(panel), monitor, work, size, gap);
        assert_eq!(y + size.1 + gap, work.bottom());
        assert_eq!(x + size.0 + gap, panel.x);

        let elsewhere = area(200, 960, 160, 64);
        let (x, _) = place(icon, Some(elsewhere), monitor, work, size, gap);
        assert_eq!(x + size.0 + gap, icon.x);
    }

    #[test]
    fn an_icon_on_the_taskbar_ignores_the_overflow_panel() {
        let monitor = area(0, 0, 1920, 1080);
        let work = area(0, 0, 1920, 1032);
        let icon = area(1500, 1044, 24, 24);
        let panel = area(1440, 960, 160, 64);
        let (size, gap) = scaled(1.0);
        let (x, y) = place(icon, Some(panel), monitor, work, size, gap);
        assert_eq!(y + size.1 + gap, work.bottom());
        assert_eq!(x + size.0 / 2, icon.centre().0);
    }

    #[test]
    fn stays_over_the_overflow_icon_when_neither_side_fits() {
        let monitor = area(0, 0, 400, 300);
        let work = area(0, 0, 400, 260);
        let icon = area(200, 200, 16, 16);
        let (size, gap) = scaled(1.0);
        assert_eq!(place(icon, None, monitor, work, size, gap), (28, gap));
    }

    #[test]
    fn a_small_work_area_keeps_the_top_visible() {
        let monitor = area(0, 0, 400, 300);
        let work = area(0, 0, 400, 260);
        let icon = area(380, 270, 16, 16);
        let (size, gap) = scaled(1.0);
        assert_eq!(
            place(icon, None, monitor, work, size, gap),
            (400 - 360 - gap, gap)
        );
    }
}
