//! A diagram is a projection over the live model. Columns, keys and names
//! belong to the model. Each page owns only membership, positions and notes.
use super::*;
use crate::i18n::{tf, tr};

const NOTE_LIMIT: usize = 200;
const PAGE_LIMIT: usize = 64;
const MAX_COORD: f32 = 1_000_000.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Routing {
    #[default]
    Curved,
    Orthogonal,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Position {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramItem {
    Table(usize),
    Note(usize),
}

impl Position {
    fn validate(self) -> Result<()> {
        ensure!(
            (0.0..=MAX_COORD).contains(&self.x) && (0.0..=MAX_COORD).contains(&self.y),
            tr("无效的画布位置")
        );
        Ok(())
    }
}

impl DiagramNote {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.title.len() <= 512
                && self.body.len() <= 8000
                && self.title.chars().count() <= 128
                && self.body.chars().count() <= 2000,
            tr("注释标题最多 128 个字，正文最多 2,000 个字")
        );
        ensure!(
            !self.title.chars().any(char::is_control)
                && self
                    .body
                    .chars()
                    .all(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t')),
            tr("注释含无效字符")
        );
        Position {
            x: self.x,
            y: self.y,
        }
        .validate()?;
        ensure!(
            (40.0..=2000.).contains(&self.width) && (30.0..=2000.).contains(&self.height),
            tr("无效的注释尺寸")
        );
        if let Some(color) = &self.color {
            ensure!(valid_hex_color(color), tr("注释颜色格式无效"));
        }
        Ok(())
    }
}

impl DiagramPage {
    fn validate(&self, known: &BTreeSet<&String>) -> Result<()> {
        identifier(&self.name)?;
        ensure!(
            self.entities.len() <= known.len() && self.positions.len() <= self.entities.len(),
            tr("图页包含过多实体或坐标")
        );
        let mut unique = BTreeSet::new();
        for name in &self.entities {
            ensure!(known.contains(name), tr("图页引用了不存在的表"));
            ensure!(unique.insert(name), tr("图页中不能重复加入同一张表"));
        }
        for (name, pos) in &self.positions {
            ensure!(unique.contains(name), tr("坐标必须对应当前图页中的表"));
            pos.validate()?;
        }
        validate_notes(&self.notes)
    }
}

fn validate_notes(notes: &[DiagramNote]) -> Result<()> {
    ensure!(
        notes.len() <= NOTE_LIMIT,
        tf!(
            "每张图最多 {NOTE_LIMIT} 条注释",
            "At most {NOTE_LIMIT} notes per diagram"
        )
    );
    notes.iter().try_for_each(DiagramNote::validate)
}

impl Document {
    pub(super) fn validate_pages(&self, known: &BTreeSet<&String>) -> Result<()> {
        validate_notes(&self.notes)?;
        ensure!(
            self.pages.len() <= PAGE_LIMIT,
            tf!(
                "一个模型最多 {PAGE_LIMIT} 张图页",
                "At most {PAGE_LIMIT} pages per model"
            )
        );
        let mut names = BTreeSet::new();
        for page in &self.pages {
            ensure!(names.insert(&page.name), tr("图页名称不能重复"));
            page.validate(known)?;
        }
        Ok(())
    }

    fn sheet_mut(&mut self, index: usize) -> Result<&mut DiagramPage> {
        self.pages.get_mut(index).context(tr("图页不存在"))
    }

    /// Update a saved view without altering the tables or other views.
    pub fn save_page(
        &mut self,
        index: Option<usize>,
        name: String,
        entities: Vec<String>,
    ) -> Result<usize> {
        identifier(&name)?;
        ensure!(
            self.pages
                .iter()
                .enumerate()
                .all(|(i, p)| Some(i) == index || p.name != name),
            tr("图页名称已存在")
        );
        ensure!(
            index.is_some() || self.pages.len() < PAGE_LIMIT,
            tf!(
                "一个模型最多 {PAGE_LIMIT} 张图页",
                "At most {PAGE_LIMIT} pages per model"
            )
        );
        ensure!(
            !entities.is_empty() && entities.len() <= 600,
            tr("选择 1 到 600 张表")
        );
        let mut page = match index {
            Some(i) => self.pages.get(i).context(tr("图页不存在"))?.clone(),
            None => DiagramPage {
                name: name.clone(),
                entities: Vec::new(),
                positions: BTreeMap::new(),
                notes: Vec::new(),
            },
        };
        page.name = name;
        page.entities = entities;
        let known = self.entities.iter().map(|e| &e.table.name).collect();
        let members = page.entities.iter().collect::<BTreeSet<_>>();
        page.positions.retain(|key, _| members.contains(key));
        page.validate(&known)?;
        let positions = self.page_layout(&page);
        let mut bottom = page
            .positions
            .iter()
            .filter_map(|(name, p)| {
                self.entities
                    .iter()
                    .find(|e| e.table.name == *name)
                    .map(|e| p.y + e.height(self.level) + 38.)
            })
            .fold(24., f32::max);
        for (key, mut pos) in positions {
            if page.positions.contains_key(&key) {
                continue;
            }
            if index.is_some() {
                pos.y = bottom;
                if let Some(entity) = self.entities.iter().find(|e| e.table.name == key) {
                    bottom += entity.height(self.level) + 38.;
                }
            }
            page.positions.insert(key, pos);
        }
        page.validate(&known)?;
        if let Some(i) = index {
            *self.sheet_mut(i)? = page;
            Ok(i)
        } else {
            let i = self.pages.len();
            self.pages.push(page);
            Ok(i)
        }
    }

    pub fn remove_page(&mut self, index: usize) -> Result<()> {
        ensure!(index < self.pages.len(), tr("图页不存在"));
        self.pages.remove(index);
        Ok(())
    }

    pub fn arrange(&mut self, page: Option<usize>) -> Result<()> {
        if let Some(i) = page {
            let positions = self.page_layout(self.pages.get(i).context(tr("图页不存在"))?);
            self.sheet_mut(i)?.positions = positions;
        } else {
            self.layout();
        }
        Ok(())
    }

    pub fn align_to_grid(&mut self, page: Option<usize>, step: f32) -> Result<()> {
        ensure!((4.0..=100.).contains(&step), tr("无效的网格间距"));
        let snap = |v: f32| ((v / step).round() * step).clamp(0., MAX_COORD);
        if let Some(i) = page {
            let sheet = self.sheet_mut(i)?;
            for p in sheet.positions.values_mut() {
                p.x = snap(p.x);
                p.y = snap(p.y);
            }
        } else {
            for e in &mut self.entities {
                e.x = snap(e.x);
                e.y = snap(e.y);
            }
        }
        for n in self.notes_mut(page)? {
            n.x = snap(n.x);
            n.y = snap(n.y);
        }
        Ok(())
    }

    pub fn move_item(
        &mut self,
        page: Option<usize>,
        item: DiagramItem,
        pos: Position,
    ) -> Result<()> {
        pos.validate()?;
        match item {
            DiagramItem::Note(index) => {
                let n = self
                    .notes_mut(page)?
                    .get_mut(index)
                    .context(tr("注释不存在"))?;
                n.x = pos.x;
                n.y = pos.y;
            }
            DiagramItem::Table(index) => {
                let table = self.entities.get_mut(index).context(tr("表不存在"))?;
                if let Some(i) = page {
                    let name = table.table.name.clone();
                    let sheet = self.sheet_mut(i)?;
                    ensure!(sheet.entities.contains(&name), tr("表不在当前图页中"));
                    sheet.positions.insert(name, pos);
                } else {
                    table.x = pos.x;
                    table.y = pos.y;
                }
            }
        }
        Ok(())
    }

    fn notes_mut(&mut self, page: Option<usize>) -> Result<&mut Vec<DiagramNote>> {
        Ok(match page {
            Some(i) => &mut self.sheet_mut(i)?.notes,
            None => &mut self.notes,
        })
    }

    pub fn save_note(
        &mut self,
        page: Option<usize>,
        index: Option<usize>,
        note: DiagramNote,
    ) -> Result<()> {
        note.validate()?;
        ensure!(!note.title.trim().is_empty(), tr("请输入注释标题"));
        let notes = self.notes_mut(page)?;
        if let Some(i) = index {
            *notes.get_mut(i).context(tr("注释不存在"))? = note;
        } else {
            ensure!(
                notes.len() < NOTE_LIMIT,
                tf!(
                    "每张图最多 {NOTE_LIMIT} 条注释",
                    "At most {NOTE_LIMIT} notes per diagram"
                )
            );
            notes.push(note);
        }
        Ok(())
    }

    pub fn remove_note(&mut self, page: Option<usize>, index: usize) -> Result<()> {
        let notes = self.notes_mut(page)?;
        ensure!(index < notes.len(), tr("注释不存在"));
        notes.remove(index);
        Ok(())
    }
}
