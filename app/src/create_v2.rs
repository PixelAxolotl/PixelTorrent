//! BitTorrent v2 and hybrid metainfo (BEP 52). The library only makes v1.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use ring::digest::{digest, Context, SHA1_FOR_LEGACY_USE_ONLY, SHA256};

/// The leaves of a file's hash tree.
const BLOCK: usize = 16 * 1024;

type Hash = [u8; 32];

/// A bencode value. A dictionary writes its keys in order, as the format asks.
pub(crate) enum Value {
    Int(u64),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Dict(BTreeMap<Vec<u8>, Value>),
}

impl Value {
    pub(crate) fn text(text: &str) -> Self {
        Self::Bytes(text.as_bytes().to_vec())
    }

    pub(crate) fn dict<const N: usize>(entries: [(&str, Value); N]) -> Self {
        let entries = entries.map(|(k, v)| (k.as_bytes().to_vec(), v));
        Self::Dict(entries.into())
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Int(n) => out.extend_from_slice(format!("i{n}e").as_bytes()),
            Self::Bytes(bytes) => {
                out.extend_from_slice(format!("{}:", bytes.len()).as_bytes());
                out.extend_from_slice(bytes);
            }
            Self::List(items) => {
                out.push(b'l');
                items.iter().for_each(|item| item.encode(out));
                out.push(b'e');
            }
            Self::Dict(entries) => {
                out.push(b'd');
                for (key, value) in entries {
                    Self::Bytes(key.clone()).encode(out);
                    value.encode(out);
                }
                out.push(b'e');
            }
        }
    }
}

/// What goes into a torrent's `info`, and beside it.
pub(crate) struct Made {
    pub info: Value,
    /// `piece layers`, by the pieces root of each file longer than a piece.
    pub piece_layers: Value,
    /// The v1 hash of a hybrid, the truncated v2 hash of a v2 torrent: what a
    /// job of it is listed under.
    pub info_hash: String,
    pub pieces: u64,
}

struct Source {
    /// Folders and name below the torrent's folder.
    parts: Vec<Vec<u8>>,
    path: PathBuf,
}

/// Every file below `dir`; links are left out, as in a v1 torrent.
fn walk(dir: &Path, parts: &mut Vec<Vec<u8>>, out: &mut Vec<Source>) -> Result<(), String> {
    let failed = |e: io::Error| format!("cannot read {}: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let kind = entry.file_type().map_err(failed)?;
        if !kind.is_dir() && !kind.is_file() {
            continue;
        }
        parts.push(name_of(&entry.path())?);
        if kind.is_dir() {
            walk(&entry.path(), parts, out)?;
        } else {
            out.push(Source {
                parts: parts.clone(),
                path: entry.path(),
            });
        }
        parts.pop();
    }
    Ok(())
}

fn name_of(path: &Path) -> Result<Vec<u8>, String> {
    let name = path.file_name().and_then(|n| n.to_str());
    let name = name.ok_or_else(|| format!("{} has no readable name", path.display()))?;
    Ok(name.as_bytes().to_vec())
}

fn sha256(data: &[u8]) -> Hash {
    let mut hash = [0; 32];
    hash.copy_from_slice(digest(&SHA256, data).as_ref());
    hash
}

/// The root over `hashes`, filled up with `pad` to `width`, a power of two.
fn root(mut hashes: Vec<Hash>, width: usize, mut pad: Hash) -> Hash {
    let mut width = width;
    while width > 1 {
        if !hashes.len().is_multiple_of(2) {
            hashes.push(pad);
        }
        let pairs = hashes.as_chunks::<2>().0.iter();
        hashes = pairs.map(|p| sha256(&p.concat())).collect();
        pad = sha256(&[pad, pad].concat());
        width /= 2;
    }
    hashes.first().copied().unwrap_or(pad)
}

/// The v1 hashes, which run on across files.
struct Pieces {
    piece: usize,
    left: usize,
    hash: Context,
    done: Vec<u8>,
}

impl Pieces {
    fn new(piece: usize) -> Self {
        Self {
            piece,
            left: piece,
            hash: Context::new(&SHA1_FOR_LEGACY_USE_ONLY),
            done: Vec::new(),
        }
    }

    fn add(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let n = self.left.min(data.len());
            self.hash.update(&data[..n]);
            data = &data[n..];
            self.left -= n;
            if self.left == 0 {
                self.close();
            }
        }
    }

    fn close(&mut self) {
        let next = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
        let hash = std::mem::replace(&mut self.hash, next).finish();
        self.done.extend_from_slice(hash.as_ref());
        self.left = self.piece;
    }

    fn finish(mut self) -> Vec<u8> {
        if self.left != self.piece {
            self.close();
        }
        self.done
    }
}

/// The hashes of one file.
struct Hashed {
    length: u64,
    /// `None` for an empty file.
    root: Option<Hash>,
    /// Of a file longer than a piece: one hash for each of its pieces.
    layer: Vec<u8>,
}

fn hash_file(path: &Path, piece: usize, mut v1: Option<&mut Pieces>) -> io::Result<Hashed> {
    let per_piece = piece / BLOCK;
    let mut file = BufReader::with_capacity(1 << 20, File::open(path)?);
    let (mut length, mut block) = (0, vec![0; BLOCK]);
    let (mut leaves, mut layer): (Vec<Hash>, Vec<Hash>) = (Vec::new(), Vec::new());
    loop {
        let mut n = 0;
        while n < BLOCK {
            match file.read(&mut block[n..])? {
                0 => break,
                read => n += read,
            }
        }
        if n == 0 {
            break;
        }
        length += n as u64;
        if let Some(v1) = v1.as_deref_mut() {
            v1.add(&block[..n]);
        }
        leaves.push(sha256(&block[..n]));
        // Held back while the file may still be no longer than one piece.
        if leaves.len() > per_piece {
            let rest = leaves.split_off(per_piece);
            layer.push(root(
                std::mem::replace(&mut leaves, rest),
                per_piece,
                [0; 32],
            ));
        }
    }
    if layer.is_empty() {
        let width = leaves.len().next_power_of_two();
        let root = (length > 0).then(|| root(leaves, width, [0; 32]));
        return Ok(Hashed {
            length,
            root,
            layer: Vec::new(),
        });
    }
    layer.push(root(leaves, per_piece, [0; 32]));
    let zero_piece = root(Vec::new(), per_piece, [0; 32]);
    let flat = layer.concat();
    let width = layer.len().next_power_of_two();
    Ok(Hashed {
        length,
        root: Some(root(layer, width, zero_piece)),
        layer: flat,
    })
}

/// Put a file into the file tree at `parts`.
fn put(tree: &mut BTreeMap<Vec<u8>, Value>, parts: &[Vec<u8>], file: Value) {
    let Some((name, below)) = parts.split_first() else {
        return;
    };
    let empty = || Value::Dict(BTreeMap::new());
    let Value::Dict(node) = tree.entry(name.clone()).or_insert_with(empty) else {
        return;
    };
    match below.is_empty() {
        true => {
            node.insert(Vec::new(), file);
        }
        false => put(node, below, file),
    }
}

/// Hash `source` into an `info` with `piece` long pieces; `hybrid` adds what a
/// v1 client reads.
pub(crate) fn make(source: &Path, piece: u32, private: bool, hybrid: bool) -> Result<Made, String> {
    let name = name_of(source)?;
    let single = source.is_file();
    let mut files = Vec::new();
    if single {
        files.push(Source {
            parts: vec![name.clone()],
            path: source.to_path_buf(),
        });
    } else {
        walk(source, &mut Vec::new(), &mut files)?;
        // The order of the file tree, which a hybrid's v1 list has to share.
        files.sort_by(|a, b| a.parts.cmp(&b.parts));
    }
    let piece = piece as u64;
    let mut v1 = hybrid.then(|| Pieces::new(piece as usize));
    let (mut tree, mut layers, mut listed) = (BTreeMap::new(), BTreeMap::new(), Vec::new());
    let (mut pieces, mut total) = (0, 0);
    for file in &files {
        let hashed = hash_file(&file.path, piece as usize, v1.as_mut())
            .map_err(|e| format!("cannot read {}: {e}", file.path.display()))?;
        total = hashed.length;
        pieces += hashed.length.div_ceil(piece);
        let mut entry = BTreeMap::from([(b"length".to_vec(), Value::Int(hashed.length))]);
        if let Some(root) = hashed.root {
            entry.insert(b"pieces root".to_vec(), Value::Bytes(root.to_vec()));
            if !hashed.layer.is_empty() {
                layers.insert(root.to_vec(), Value::Bytes(hashed.layer));
            }
        }
        put(&mut tree, &file.parts, Value::Dict(entry));
        let path = file.parts.iter().cloned().map(Value::Bytes).collect();
        listed.push(Value::dict([
            ("length", Value::Int(hashed.length)),
            ("path", Value::List(path)),
        ]));
        // Every file of a folder ends on a piece boundary, the last one too,
        // as libtorrent writes and expects it.
        let pad = (piece - hashed.length % piece) % piece;
        if let (Some(v1), true) = (&mut v1, !single && pad > 0) {
            v1.add(&vec![0; pad as usize]);
            let path = [".pad".to_owned(), pad.to_string()];
            let path = path.iter().map(|p| Value::text(p)).collect();
            listed.push(Value::dict([
                ("attr", Value::text("p")),
                ("length", Value::Int(pad)),
                ("path", Value::List(path)),
            ]));
        }
    }
    let mut info = BTreeMap::from([
        (b"file tree".to_vec(), Value::Dict(tree)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(name)),
        (b"piece length".to_vec(), Value::Int(piece)),
    ]);
    if private {
        info.insert(b"private".to_vec(), Value::Int(1));
    }
    if let Some(v1) = v1 {
        info.insert(b"pieces".to_vec(), Value::Bytes(v1.finish()));
        match single {
            true => info.insert(b"length".to_vec(), Value::Int(total)),
            false => info.insert(b"files".to_vec(), Value::List(listed)),
        };
    }
    let info = Value::Dict(info);
    let mut encoded = Vec::new();
    info.encode(&mut encoded);
    let algorithm = match hybrid {
        true => &SHA1_FOR_LEGACY_USE_ONLY,
        false => &SHA256,
    };
    let hash = digest(algorithm, &encoded);
    let info_hash = hash.as_ref()[..20].iter().map(|b| format!("{b:02x}"));
    Ok(Made {
        info,
        piece_layers: Value::Dict(layers),
        info_hash: info_hash.collect(),
        pieces,
    })
}
