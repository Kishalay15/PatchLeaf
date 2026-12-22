use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_kit::fonts::{FontStore, embedded, system};
use typst_layout::PagedDocument;

fn shared_fonts() -> Arc<FontStore> {
    static FONTS: OnceLock<Arc<FontStore>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut store = FontStore::new();
            store.extend(embedded());
            store.extend(system());
            Arc::new(store)
        })
        .clone()
}

pub struct LocalWorld {
    root: PathBuf,
    main_id: FileId,
    main_rel: String,
    library: LazyHash<Library>,
    fonts: Arc<FontStore>,
    overrides: HashMap<PathBuf, String>,
    cache: Mutex<HashMap<FileId, Source>>,
}

impl LocalWorld {
    pub fn new(main_path: PathBuf) -> Result<Self, String> {
        let canon = fs::canonicalize(&main_path)
            .map_err(|e| format!("cannot open {}: {e}", main_path.display()))?;
        let root = canon
            .parent()
            .ok_or_else(|| "main file has no parent directory".to_string())?
            .to_path_buf();
        let file_name = canon
            .file_name()
            .ok_or_else(|| "main file has no name".to_string())?
            .to_string_lossy()
            .into_owned();
        let vpath = VirtualPath::new(&file_name)
            .map_err(|e| format!("invalid path {file_name}: {e:?}"))?;
        let main_id = RootedPath::new(VirtualRoot::Project, vpath).intern();

        let fonts = shared_fonts();

        Ok(Self {
            root,
            main_id,
            main_rel: file_name,
            library: LazyHash::new(Library::builder().build()),
            fonts,
            overrides: HashMap::new(),
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn compile(&self) -> Result<PagedDocument, Vec<String>> {
        self.cache.lock().unwrap().clear();
        typst::compile::<PagedDocument>(self)
            .output
            .map_err(|errs| errs.into_iter().map(|d| d.message.to_string()).collect())
    }

    pub fn set_override(&mut self, path: &Path, content: String) {
        let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.overrides.insert(key, content);
        self.cache.lock().unwrap().clear();
    }

    pub fn clear_override(&mut self, path: &Path) {
        let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.overrides.remove(&key);
        self.cache.lock().unwrap().clear();
    }

    pub fn main_rel(&self) -> &str {
        &self.main_rel
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a project-relative path strictly inside `self.root`.
    pub fn resolve_path(&self, rel: &str) -> Result<PathBuf, String> {
        let p = Path::new(rel);
        if p.is_absolute() {
            return Err("absolute paths are not allowed".into());
        }
        let mut clean = PathBuf::new();
        for comp in p.components() {
            match comp {
                Component::Normal(seg) => clean.push(seg),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !clean.pop() {
                        return Err("path escapes project root".into());
                    }
                }
                _ => return Err("invalid path component".into()),
            }
        }
        let full = self.root.join(&clean);
        let target = if full.exists() {
            fs::canonicalize(&full).map_err(|e| format!("cannot resolve {rel}: {e}"))?
        } else {
            full
        };
        if !target.starts_with(&self.root) {
            return Err("path escapes project root".into());
        }
        Ok(target)
    }

    pub fn read_source_text(&self, file_id: FileId) -> Option<(PathBuf, String)> {
        let rel = file_id.get().vpath().get_without_slash().to_string();
        let abs = self.resolve_path(&rel).ok()?;
        let text = self
            .overrides
            .get(&abs)
            .cloned()
            .or_else(|| fs::read_to_string(&abs).ok())?;
        Some((abs, text))
    }

    pub fn rel_path(&self, file_id: FileId) -> String {
        file_id.get().vpath().get_without_slash().to_string()
    }

    fn disk_path(&self, id: FileId) -> FileResult<PathBuf> {
        let rel = id.get().vpath().get_without_slash();
        self.resolve_path(rel)
            .map_err(|_| FileError::AccessDenied)
    }
}

impl World for LocalWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.fonts.book()
    }

    fn main(&self) -> FileId {
        self.main_id
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if let Some(src) = self.cache.lock().unwrap().get(&id) {
            return Ok(src.clone());
        }
        let abs = self.disk_path(id)?;
        let text = if let Some(ov) = self.overrides.get(&abs) {
            ov.clone()
        } else {
            fs::read_to_string(&abs).map_err(|e| FileError::from_io(e, &abs))?
        };
        let src = Source::new(id, text);
        self.cache.lock().unwrap().insert(id, src.clone());
        Ok(src)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        let abs = self.disk_path(id)?;
        if let Some(ov) = self.overrides.get(&abs) {
            return Ok(Bytes::from_string(ov.clone()));
        }
        let bytes = fs::read(&abs).map_err(|e| FileError::from_io(e, &abs))?;
        Ok(Bytes::new(bytes))
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.font(index)
    }

    fn today(&self, _offset: Option<Duration>) -> Option<Datetime> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("typst_edit_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn compiles_minimal_typst_file() {
        let dir = tmp_dir("compile");
        let file = dir.join("doc.typ");
        fs::write(&file, "Hello Typst").unwrap();
        let world = LocalWorld::new(file).unwrap();
        let doc = world.compile().unwrap();
        assert_eq!(doc.pages().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_path_traversal_outside_root() {
        let dir = tmp_dir("traversal");
        let file = dir.join("doc.typ");
        fs::write(&file, "hi").unwrap();
        let world = LocalWorld::new(file).unwrap();
        assert!(world.resolve_path("../etc/passwd").is_err());
        assert!(world.resolve_path("/etc/passwd").is_err());
        assert!(world.resolve_path("doc.typ").is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn override_changes_compile_without_touching_disk() {
        let dir = tmp_dir("override");
        let file = dir.join("doc.typ");
        fs::write(&file, "Page one").unwrap();
        let mut world = LocalWorld::new(file.clone()).unwrap();
        world.set_override(&file, "Page one\n#pagebreak()\nPage two".into());
        let doc = world.compile().unwrap();
        assert_eq!(doc.pages().len(), 2);
        assert_eq!(fs::read_to_string(&file).unwrap(), "Page one");
        world.clear_override(&file);
        assert_eq!(world.compile().unwrap().pages().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }
}
