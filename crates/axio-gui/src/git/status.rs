#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Status {
    pub branch: Branch,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Branch {
    pub oid: Option<Vec<u8>>,
    pub head: BranchHead,
    pub upstream: Option<Vec<u8>>,
    pub divergence: Option<Divergence>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum BranchHead {
    Named(Vec<u8>),
    Detached,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Divergence {
    pub ahead: u64,
    pub behind: u64,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Entry {
    Ordinary {
        path: Vec<u8>,
        changes: Changes,
    },
    RenamedOrCopied {
        path: Vec<u8>,
        original: Vec<u8>,
        kind: MoveKind,
        similarity: u8,
        changes: Changes,
    },
    Unmerged {
        path: Vec<u8>,
        conflict: Conflict,
    },
    Untracked {
        path: Vec<u8>,
    },
    Ignored {
        path: Vec<u8>,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Changes {
    pub staged: Change,
    pub unstaged: Change,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Change {
    Unchanged,
    Modified,
    TypeChanged,
    Added,
    Deleted,
    Renamed,
    Copied,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum MoveKind {
    Rename,
    Copy,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Conflict {
    BothDeleted,
    AddedByUs,
    DeletedByThem,
    AddedByThem,
    DeletedByUs,
    BothAdded,
    BothModified,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum StatusError {
    MissingTerminator,
    MissingBranch,
    InvalidRecord { record: usize },
}

impl Status {
    pub fn parse(input: &[u8]) -> Result<Self, StatusError> {
        let input = input
            .strip_suffix(b"\0")
            .ok_or(StatusError::MissingTerminator)?;
        let mut records = input.split(|&byte| byte == 0).enumerate();
        let (mut oid, mut head, mut upstream, mut divergence) = (None, None, None, None);
        let mut entries = Vec::new();
        while let Some((record, bytes)) = records.next() {
            let error = StatusError::InvalidRecord { record };
            if let Some(header) = bytes.strip_prefix(b"# ") {
                let mut parts = header.splitn(2, |&byte| byte == b' ');
                match parts.next().unwrap_or_default() {
                    b"branch.oid" if oid.is_none() => {
                        oid = Some(match parts.next() {
                            Some(b"(initial)") => None,
                            Some(value) if is_oid(value) => Some(value.to_vec()),
                            _ => return Err(error),
                        });
                    }
                    b"branch.head" if head.is_none() => {
                        let value = parts.next().and_then(nonempty).ok_or(error)?;
                        head = Some(match value {
                            b"(detached)" => BranchHead::Detached,
                            name => BranchHead::Named(name.to_vec()),
                        });
                    }
                    b"branch.upstream" if upstream.is_none() => {
                        upstream = Some(parts.next().and_then(nonempty).ok_or(error)?.to_vec());
                    }
                    b"branch.ab" if divergence.is_none() => {
                        divergence = Some(parts.next().and_then(parse_divergence).ok_or(error)?);
                    }
                    b"" | b"branch.oid" | b"branch.head" | b"branch.upstream" | b"branch.ab" => {
                        return Err(error);
                    }
                    _ => {}
                }
            } else {
                entries.push(
                    parse_entry(bytes, || records.next().map(|(_, path)| path)).ok_or(error)?,
                );
            }
        }
        let oid = oid.ok_or(StatusError::MissingBranch)?;
        let head = head.ok_or(StatusError::MissingBranch)?;
        if (divergence.is_some() && upstream.is_none())
            || (head == BranchHead::Detached && (oid.is_none() || upstream.is_some()))
        {
            return Err(StatusError::MissingBranch);
        }
        Ok(Self {
            branch: Branch {
                oid,
                head,
                upstream,
                divergence: divergence.flatten(),
            },
            entries,
        })
    }
}

fn parse_entry<'a>(bytes: &'a [u8], original: impl FnOnce() -> Option<&'a [u8]>) -> Option<Entry> {
    let [kind, b' ', rest @ ..] = bytes else {
        return None;
    };
    match kind {
        b'1' => {
            let [xy, submodule, mh, mi, mw, hh, hi, path] = fields(rest)?;
            tracked_fields(submodule, &[mh, mi, mw], &[hh, hi])?;
            let changes = parse_changes(xy)?;
            if [changes.staged, changes.unstaged]
                .iter()
                .any(|change| matches!(change, Change::Renamed | Change::Copied))
            {
                return None;
            }
            Some(Entry::Ordinary {
                path: path.to_vec(),
                changes,
            })
        }
        b'2' => {
            let [xy, submodule, mh, mi, mw, hh, hi, score, path] = fields(rest)?;
            tracked_fields(submodule, &[mh, mi, mw], &[hh, hi])?;
            let changes = parse_changes(xy)?;
            let (kind, change, score) = match score {
                [b'R', score @ ..] => (MoveKind::Rename, Change::Renamed, score),
                [b'C', score @ ..] => (MoveKind::Copy, Change::Copied, score),
                _ => return None,
            };
            let similarity = decimal::<u8>(score).filter(|score| *score <= 100)?;
            if changes.staged != change && changes.unstaged != change {
                return None;
            }
            Some(Entry::RenamedOrCopied {
                path: path.to_vec(),
                original: nonempty(original()?)?.to_vec(),
                kind,
                similarity,
                changes,
            })
        }
        b'u' => {
            let [xy, submodule, m1, m2, m3, mw, h1, h2, h3, path] = fields(rest)?;
            tracked_fields(submodule, &[m1, m2, m3, mw], &[h1, h2, h3])?;
            let conflict = match xy {
                b"DD" => Conflict::BothDeleted,
                b"AU" => Conflict::AddedByUs,
                b"UD" => Conflict::DeletedByThem,
                b"UA" => Conflict::AddedByThem,
                b"DU" => Conflict::DeletedByUs,
                b"AA" => Conflict::BothAdded,
                b"UU" => Conflict::BothModified,
                _ => return None,
            };
            Some(Entry::Unmerged {
                path: path.to_vec(),
                conflict,
            })
        }
        b'?' => Some(Entry::Untracked {
            path: nonempty(rest)?.to_vec(),
        }),
        b'!' => Some(Entry::Ignored {
            path: nonempty(rest)?.to_vec(),
        }),
        _ => None,
    }
}

fn fields<const N: usize>(input: &[u8]) -> Option<[&[u8]; N]> {
    // The last field is an unquoted path and can itself contain spaces.
    let mut parts = input.splitn(N, |&byte| byte == b' ');
    let mut fields = [b"".as_slice(); N];
    for field in &mut fields {
        *field = nonempty(parts.next()?)?;
    }
    Some(fields)
}

fn tracked_fields(submodule: &[u8], modes: &[&[u8]], oids: &[&[u8]]) -> Option<()> {
    let submodule_ok = matches!(
        submodule,
        b"N..." | [b'S', b'C' | b'.', b'M' | b'.', b'U' | b'.']
    );
    let modes_ok = modes
        .iter()
        .all(|mode| mode.len() == 6 && mode.iter().all(|byte| matches!(byte, b'0'..=b'7')));
    (submodule_ok && modes_ok && oids.iter().all(|oid| is_oid(oid))).then_some(())
}

fn is_oid(value: &[u8]) -> bool {
    matches!(value.len(), 40 | 64) && value.iter().all(u8::is_ascii_hexdigit)
}

fn parse_changes(xy: &[u8]) -> Option<Changes> {
    let [staged, unstaged] = *xy else {
        return None;
    };
    fn change(byte: u8) -> Option<Change> {
        Some(match byte {
            b'.' => Change::Unchanged,
            b'M' => Change::Modified,
            b'T' => Change::TypeChanged,
            b'A' => Change::Added,
            b'D' => Change::Deleted,
            b'R' => Change::Renamed,
            b'C' => Change::Copied,
            _ => return None,
        })
    }
    if xy == b".." {
        return None;
    }
    Some(Changes {
        staged: change(staged)?,
        unstaged: change(unstaged)?,
    })
}

fn parse_divergence(input: &[u8]) -> Option<Option<Divergence>> {
    if input == b"+? -?" {
        return Some(None);
    }
    let [ahead, behind] = fields(input)?;
    Some(Some(Divergence {
        ahead: decimal(ahead.strip_prefix(b"+")?)?,
        behind: decimal(behind.strip_prefix(b"-")?)?,
    }))
}

fn decimal<T: std::str::FromStr>(input: &[u8]) -> Option<T> {
    if !input.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(input).ok()?.parse().ok()
}

fn nonempty(input: &[u8]) -> Option<&[u8]> {
    (!input.is_empty()).then_some(input)
}
