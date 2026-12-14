use hashlink::LinkedHashSet;
use log::debug;
use saphyr::YamlDataOwned;

use crate::path::{NonEmptyPath, Path, Segment};

/// A whole entry (key-value pair or array element) that was added or removed.
/// Carries enough context — the key node or index — to render the entry in place.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Entry {
    /// A key-value pair out of a mapping.
    KV {
        key: saphyr::MarkedYamlOwned,
        value: saphyr::MarkedYamlOwned,
    },
    /// An element from an array.
    ArrayElement {
        index: u32,
        value: saphyr::MarkedYamlOwned,
    },
}

impl Entry {
    pub fn height(&self) -> usize {
        let (start, end) = match self {
            Entry::KV { key, value } => (key.span.start.line(), value.span.end.line()),
            Entry::ArrayElement { value, .. } => (value.span.start.line(), value.span.end.line()),
        };
        std::cmp::max(end - start, 1)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Difference {
    Added {
        path: NonEmptyPath,
        value: Entry,
    },
    Removed {
        path: NonEmptyPath,
        value: Entry,
    },
    Changed {
        /// `None` when the change is at the document root (no key to navigate to it).
        path: Option<NonEmptyPath>,
        left: saphyr::MarkedYamlOwned,
        right: saphyr::MarkedYamlOwned,
    },
    Moved {
        original_path: NonEmptyPath,
        new_path: NonEmptyPath,
    },
}

impl Difference {
    pub fn path(&self) -> Option<&NonEmptyPath> {
        match self {
            Difference::Added { path, .. } => Some(path),
            Difference::Removed { path, .. } => Some(path),
            Difference::Changed { path, .. } => path.as_ref(),
            Difference::Moved { original_path, .. } => Some(original_path),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayOrdering {
    Fixed,
    Dynamic,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Context {
    path: Path,
    pub array_ordering: ArrayOrdering,
}

impl Default for Context {
    fn default() -> Self {
        Self {
            path: Path::default(),
            array_ordering: ArrayOrdering::Fixed,
        }
    }
}

impl Context {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_key(&self, key: impl Into<Segment>) -> Context {
        let mut copy = self.clone();
        copy.path = self.path.push(key);
        copy
    }
}

/// Under a given context `ctx`, extract the differences between `left` and `right`
pub fn diff(
    ctx: Context,
    left: &saphyr::MarkedYamlOwned,
    right: &saphyr::MarkedYamlOwned,
) -> Vec<Difference> {
    match (&left.data, &right.data) {
        (YamlDataOwned::Mapping(left_mapping), YamlDataOwned::Mapping(right_mapping)) => {
            let left_keys: LinkedHashSet<_> = left_mapping.keys().collect();
            let right_keys: LinkedHashSet<_> = right_mapping.keys().collect();

            let all_keys: LinkedHashSet<_> = left_keys.union(&right_keys).collect();
            let mut diffs = Vec::new();
            // I want to do this differently.
            for key in all_keys {
                let Ok(key_segment) = Segment::try_from(key.data.clone()) else {
                    continue;
                };
                match (left_mapping.get(key), right_mapping.get(key)) {
                    (None, None) => unreachable!("the key must be from either left or right!"),
                    (None, Some(addition)) => {
                        let mut right_copy = right.clone();
                        let fields = right_copy.data.as_mapping_mut().unwrap();
                        fields.retain_with_order(|k, _| k == *key);

                        debug!("Original span: {:?}", right.span);
                        debug!("Modified span: {:?}", right_copy.span);

                        diffs.push(Difference::Added {
                            path: ctx.path.push_non_empty(key_segment),
                            value: Entry::KV {
                                key: (*key).clone(),
                                value: (*addition).clone(),
                            },
                        })
                    }
                    (Some(removal), None) => {
                        let mut left_copy = left.clone();
                        let fields = left_copy.data.as_mapping_mut().unwrap();
                        fields.retain_with_order(|k, _| k == *key);

                        debug!("Original span: {:?}", left.span);
                        debug!("Modified span: {:?}", left_copy.span);

                        diffs.push(Difference::Removed {
                            path: ctx.path.push_non_empty(key_segment),
                            value: Entry::KV {
                                key: (*key).clone(),
                                value: (*removal).clone(),
                            },
                        })
                    }
                    (Some(left), Some(right)) => {
                        diffs.append(&mut diff(ctx.for_key(key_segment), left, right));
                    }
                }
            }
            diffs
        }
        (YamlDataOwned::Sequence(left_elements), YamlDataOwned::Sequence(right_elements)) => {
            if ctx.array_ordering == ArrayOrdering::Fixed {
                // we start by comparing the in order
                let max_element_idx = std::cmp::max(left_elements.len(), right_elements.len());
                let mut diffs = Vec::new();
                for idx in 0..max_element_idx {
                    match (left_elements.get(idx), right_elements.get(idx)) {
                        (None, None) => {
                            unreachable!("the index must be from either left or right!")
                        }
                        (None, Some(addition)) => diffs.push(Difference::Added {
                            path: ctx.path.push_non_empty(idx),
                            value: Entry::ArrayElement {
                                index: idx as u32,
                                value: (*addition).clone(),
                            },
                        }),
                        (Some(removal), None) => diffs.push(Difference::Removed {
                            path: ctx.path.push_non_empty(idx),
                            value: Entry::ArrayElement {
                                index: idx as u32,
                                value: (*removal).clone(),
                            },
                        }),
                        (Some(left), Some(right)) => {
                            diffs.append(&mut diff(ctx.for_key(idx), left, right));
                        }
                    }
                }
                diffs
            } else {
                // TODO: Optimize this O(n²) approach for large arrays - consider using LCS or similar algorithms
                let mut difference_matrix =
                    vec![vec![Vec::<Difference>::new(); right_elements.len()]; left_elements.len()];

                for (ldx, left_value) in left_elements.iter().enumerate() {
                    for (rdx, right_value) in right_elements.iter().enumerate() {
                        difference_matrix[ldx][rdx] =
                            diff(ctx.for_key(ldx), left_value, right_value);
                    }
                }

                let MatchingOutcome {
                    added,
                    removed,
                    changed,
                    moved,
                } = minimize_differences(&difference_matrix);

                let mut diffs = Vec::new();
                for idx in removed {
                    diffs.push(Difference::Removed {
                        path: ctx.path.push_non_empty(idx),
                        value: Entry::ArrayElement {
                            index: idx as u32,
                            value: left_elements[idx].clone(),
                        },
                    });
                }

                for idx in added {
                    diffs.push(Difference::Added {
                        path: ctx.path.push_non_empty(idx),
                        value: Entry::ArrayElement {
                            index: idx as u32,
                            value: right_elements[idx].clone(),
                        },
                    });
                }

                for (ldx, rdx) in moved {
                    diffs.push(Difference::Moved {
                        original_path: ctx.path.push_non_empty(ldx),
                        new_path: ctx.path.push_non_empty(rdx),
                    });
                }

                diffs.append(&mut changed.into_iter().flat_map(|(_, _, diff)| diff).collect());
                diffs
            }
        }
        // if the values are the same, no need to further diff
        (left, right) if left == right => Vec::new(),
        _ => {
            vec![Difference::Changed {
                path: NonEmptyPath::try_from(ctx.path.clone()).ok(),
                left: left.clone(),
                right: right.clone(),
            }]
        }
    }
}

type DiffMatrix = Vec<Vec<Vec<Difference>>>;

struct MatchingOutcome {
    added: Vec<usize>,
    removed: Vec<usize>,
    moved: Vec<(usize, usize)>,
    changed: Vec<(usize, usize, Vec<Difference>)>,
}

/// Take in a matrix of differences and pair up left and right indices so that
/// the total amount of differences stays small.
///
/// Pairs are ranked globally (not per left element) by how many differences they
/// have, so an identical element always wins over a merely similar one. Ties
/// prefer pairs that kept their position, then pairs that moved the least.
fn minimize_differences(matrix: &DiffMatrix) -> MatchingOutcome {
    let left_len = matrix.len();
    let right_len = matrix.first().map_or(0, |m| m.len());

    let mut candidates: Vec<(usize, usize)> = (0..left_len)
        .flat_map(|ldx| (0..right_len).map(move |rdx| (ldx, rdx)))
        .collect();
    candidates.sort_by_key(|&(ldx, rdx)| (matrix[ldx][rdx].len(), ldx.abs_diff(rdx), ldx));

    let mut used_left = vec![false; left_len];
    let mut used_right = vec![false; right_len];
    let mut pairs = Vec::new();
    for (ldx, rdx) in candidates {
        if used_left[ldx] || used_right[rdx] {
            continue;
        }
        used_left[ldx] = true;
        used_right[rdx] = true;
        pairs.push((ldx, rdx));
    }
    pairs.sort();

    let mut moved = Vec::new();
    let mut changed = Vec::new();
    for (ldx, rdx) in pairs {
        let diffs = &matrix[ldx][rdx];
        if !diffs.is_empty() {
            changed.push((ldx, rdx, diffs.clone()));
        } else if ldx != rdx {
            moved.push((ldx, rdx));
        }
    }

    MatchingOutcome {
        added: (0..right_len).filter(|&rdx| !used_right[rdx]).collect(),
        removed: (0..left_len).filter(|&ldx| !used_left[ldx]).collect(),
        moved,
        changed,
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use indoc::indoc;
    use pretty_assertions::assert_eq;
    use saphyr::{LoadableYamlNode, MarkedYamlOwned, Scalar};

    use crate::diff::{ArrayOrdering, Entry};

    use crate::path::NonEmptyPath;

    use super::{Context, Difference, diff};

    pub fn string_value(value: impl Into<String>) -> MarkedYamlOwned {
        MarkedYamlOwned::scalar_from_string(value.into())
    }

    #[test]
    fn boolean_keys_are_tracked() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        true: old_value
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        true: new_value
        "#})
        .unwrap();

        let differences = diff(Context::new(), &left[0], &right[0]);
        assert_eq!(
            differences,
            vec![Difference::Changed {
                path: Some(
                    NonEmptyPath::try_new(vec![crate::path::Segment::Boolean(true)]).unwrap()
                ),
                left: string_value("old_value"),
                right: string_value("new_value"),
            }]
        );
    }

    #[test]
    fn root_level_scalar_diff_has_no_path() {
        // Diffing two differing scalars at the root level produces a Changed
        // difference with path: None, since there is no key to navigate to it.
        let left = string_value("hello");
        let right = string_value("world");
        let differences = diff(Context::new(), &left, &right);
        assert_eq!(
            differences,
            vec![Difference::Changed {
                path: None,
                left: string_value("hello"),
                right: string_value("world"),
            }]
        );
    }

    #[test]
    fn simple_values_changes() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          bar: 1
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          bar: 2
        "#})
        .unwrap();

        let differences = diff(Context::new(), &left[0], &right[0]);

        assert_eq!(
            differences,
            vec![Difference::Changed {
                left: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(
                    Scalar::Integer(1)
                )),
                right: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(
                    Scalar::Integer(2)
                )),
                path: Some(NonEmptyPath::try_new(vec!["foo".into(), "bar".into()]).unwrap())
            }]
        )
    }

    #[test]
    fn added_or_changed_element_in_array() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          - a
          - b
          - c
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          - x
          - b
          - c
          - d
        "#})
        .unwrap();

        let differences = diff(Context::new(), &left[0], &right[0]);

        assert_eq!(
            differences,
            vec![
                Difference::Changed {
                    left: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(
                        Scalar::String("a".into())
                    )),
                    right: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(
                        Scalar::String("x".into())
                    )),
                    path: Some(NonEmptyPath::try_new(vec!["foo".into(), 0.into()]).unwrap())
                },
                Difference::Added {
                    path: NonEmptyPath::try_new(vec!["foo".into(), 3.into()]).unwrap(),
                    value: Entry::ArrayElement {
                        index: 3,
                        value: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(
                            Scalar::String("d".into())
                        ))
                    },
                }
            ]
        )
    }

    #[test]
    fn removed_element_in_vector() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          - a
          - b
          - c
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          - a
          - b
        "#})
        .unwrap();

        let differences = diff(Context::new(), &left[0], &right[0]);

        assert_eq!(
            differences,
            vec![Difference::Removed {
                path: NonEmptyPath::try_new(vec!["foo".into(), 2.into()]).unwrap(),
                value: Entry::ArrayElement {
                    index: 2,
                    value: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(
                        Scalar::String("c".into())
                    ))
                },
            }]
        )
    }

    #[test]
    fn type_change() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          bar: "12"
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          bar: false
        "#})
        .unwrap();

        let differences = diff(Context::new(), &left[0], &right[0]);

        assert_eq!(
            differences,
            vec![Difference::Changed {
                left: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(Scalar::String(
                    "12".into()
                ))),
                right: saphyr::MarkedYamlOwned::from_bare_yaml(saphyr::Yaml::Value(
                    Scalar::Boolean(false)
                )),
                path: Some(NonEmptyPath::try_new(vec!["foo".into(), "bar".into()]).unwrap())
            },]
        )
    }

    #[test]
    fn object_removed() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          before: true
          thing:
            a: 1
            b: 2
          bar: "12"
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        foo:
          before: true
          # thing:
          #   a: 1
          #   b: 2
          bar: "12"
        "#})
        .unwrap();

        let differences = diff(Context::new(), &left[0], &right[0]);

        expect![[r#"
            [
                Removed {
                    path: NonEmptyPath(
                        Path(
                            [
                                Field(
                                    "foo",
                                ),
                                Field(
                                    "thing",
                                ),
                            ],
                        ),
                    ),
                    value: KV {
                        key: MarkedYamlOwned {
                            span: Span {
                                start: Marker {
                                    index: 22,
                                    line: 3,
                                    col: 2,
                                },
                                end: Marker {
                                    index: 27,
                                    line: 3,
                                    col: 7,
                                },
                            },
                            data: Value(
                                String(
                                    "thing",
                                ),
                            ),
                        },
                        value: MarkedYamlOwned {
                            span: Span {
                                start: Marker {
                                    index: 33,
                                    line: 4,
                                    col: 4,
                                },
                                end: Marker {
                                    index: 49,
                                    line: 6,
                                    col: 2,
                                },
                            },
                            data: Mapping(
                                {
                                    MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 33,
                                                line: 4,
                                                col: 4,
                                            },
                                            end: Marker {
                                                index: 34,
                                                line: 4,
                                                col: 5,
                                            },
                                        },
                                        data: Value(
                                            String(
                                                "a",
                                            ),
                                        ),
                                    }: MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 36,
                                                line: 4,
                                                col: 7,
                                            },
                                            end: Marker {
                                                index: 37,
                                                line: 4,
                                                col: 8,
                                            },
                                        },
                                        data: Value(
                                            Integer(
                                                1,
                                            ),
                                        ),
                                    },
                                    MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 42,
                                                line: 5,
                                                col: 4,
                                            },
                                            end: Marker {
                                                index: 43,
                                                line: 5,
                                                col: 5,
                                            },
                                        },
                                        data: Value(
                                            String(
                                                "b",
                                            ),
                                        ),
                                    }: MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 45,
                                                line: 5,
                                                col: 7,
                                            },
                                            end: Marker {
                                                index: 46,
                                                line: 5,
                                                col: 8,
                                            },
                                        },
                                        data: Value(
                                            Integer(
                                                2,
                                            ),
                                        ),
                                    },
                                },
                            ),
                        },
                    },
                },
            ]
        "#]]
        .assert_debug_eq(&differences);
    }

    #[test]
    fn netpol_example() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        egress:
          - ports:
            - port: 80
              protocol: TCP
            to:
            - ipBlock:
                cidr: 169.254.169.254/32
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        egress:
          - ports:
            - port: 80
            to:
            - ipBlock:
                cidr: 169.254.169.254/32
        "#})
        .unwrap();
        let differences = diff(Context::new(), &left[0], &right[0]);

        assert_eq!(
            differences,
            vec![Difference::Removed {
                path: NonEmptyPath::try_new(vec![
                    "egress".into(),
                    0.into(),
                    "ports".into(),
                    0.into(),
                    "protocol".into()
                ])
                .unwrap(),
                value: Entry::KV {
                    key: string_value("protocol"),
                    value: string_value("TCP")
                },
            }]
        )
    }

    #[test]
    fn detect_when_some_elements_have_been_moved_and_others_have_been_added() {
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        some_list:
          - name: alpha
            value:
              wheels: 1
              doors: 1
          - name: bravo
            value:
              wheels: 2
              doors: 2
          - name: charlie
            value:
              wheels: 3
              doors: 3
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        some_list:
          - name: bravo
            value:
              wheels: 2
              doors: 2
          - name: lambda
            value:
              wheels: 9
              doors: 9
          - name: charlie
            value:
              wheels: 3
              doors: 3
          - name: alpha
            value:
              wheels: 1
              doors: 2 # <--- slightly changed!
        "#})
        .unwrap();

        let mut ctx = Context::new();
        ctx.array_ordering = ArrayOrdering::Dynamic;

        let differences = diff(ctx, &left[0], &right[0]);
        expect![[r#"
            [
                Added {
                    path: NonEmptyPath(
                        Path(
                            [
                                Field(
                                    "some_list",
                                ),
                                Index(
                                    1,
                                ),
                            ],
                        ),
                    ),
                    value: ArrayElement {
                        index: 1,
                        value: MarkedYamlOwned {
                            span: Span {
                                start: Marker {
                                    index: 73,
                                    line: 6,
                                    col: 4,
                                },
                                end: Marker {
                                    index: 130,
                                    line: 10,
                                    col: 2,
                                },
                            },
                            data: Mapping(
                                {
                                    MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 73,
                                                line: 6,
                                                col: 4,
                                            },
                                            end: Marker {
                                                index: 77,
                                                line: 6,
                                                col: 8,
                                            },
                                        },
                                        data: Value(
                                            String(
                                                "name",
                                            ),
                                        ),
                                    }: MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 79,
                                                line: 6,
                                                col: 10,
                                            },
                                            end: Marker {
                                                index: 85,
                                                line: 6,
                                                col: 16,
                                            },
                                        },
                                        data: Value(
                                            String(
                                                "lambda",
                                            ),
                                        ),
                                    },
                                    MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 90,
                                                line: 7,
                                                col: 4,
                                            },
                                            end: Marker {
                                                index: 95,
                                                line: 7,
                                                col: 9,
                                            },
                                        },
                                        data: Value(
                                            String(
                                                "value",
                                            ),
                                        ),
                                    }: MarkedYamlOwned {
                                        span: Span {
                                            start: Marker {
                                                index: 103,
                                                line: 8,
                                                col: 6,
                                            },
                                            end: Marker {
                                                index: 130,
                                                line: 10,
                                                col: 2,
                                            },
                                        },
                                        data: Mapping(
                                            {
                                                MarkedYamlOwned {
                                                    span: Span {
                                                        start: Marker {
                                                            index: 103,
                                                            line: 8,
                                                            col: 6,
                                                        },
                                                        end: Marker {
                                                            index: 109,
                                                            line: 8,
                                                            col: 12,
                                                        },
                                                    },
                                                    data: Value(
                                                        String(
                                                            "wheels",
                                                        ),
                                                    ),
                                                }: MarkedYamlOwned {
                                                    span: Span {
                                                        start: Marker {
                                                            index: 111,
                                                            line: 8,
                                                            col: 14,
                                                        },
                                                        end: Marker {
                                                            index: 112,
                                                            line: 8,
                                                            col: 15,
                                                        },
                                                    },
                                                    data: Value(
                                                        Integer(
                                                            9,
                                                        ),
                                                    ),
                                                },
                                                MarkedYamlOwned {
                                                    span: Span {
                                                        start: Marker {
                                                            index: 119,
                                                            line: 9,
                                                            col: 6,
                                                        },
                                                        end: Marker {
                                                            index: 124,
                                                            line: 9,
                                                            col: 11,
                                                        },
                                                    },
                                                    data: Value(
                                                        String(
                                                            "doors",
                                                        ),
                                                    ),
                                                }: MarkedYamlOwned {
                                                    span: Span {
                                                        start: Marker {
                                                            index: 126,
                                                            line: 9,
                                                            col: 13,
                                                        },
                                                        end: Marker {
                                                            index: 127,
                                                            line: 9,
                                                            col: 14,
                                                        },
                                                    },
                                                    data: Value(
                                                        Integer(
                                                            9,
                                                        ),
                                                    ),
                                                },
                                            },
                                        ),
                                    },
                                },
                            ),
                        },
                    },
                },
                Moved {
                    original_path: NonEmptyPath(
                        Path(
                            [
                                Field(
                                    "some_list",
                                ),
                                Index(
                                    1,
                                ),
                            ],
                        ),
                    ),
                    new_path: NonEmptyPath(
                        Path(
                            [
                                Field(
                                    "some_list",
                                ),
                                Index(
                                    0,
                                ),
                            ],
                        ),
                    ),
                },
                Changed {
                    path: Some(
                        NonEmptyPath(
                            Path(
                                [
                                    Field(
                                        "some_list",
                                    ),
                                    Index(
                                        0,
                                    ),
                                    Field(
                                        "value",
                                    ),
                                    Field(
                                        "doors",
                                    ),
                                ],
                            ),
                        ),
                    ),
                    left: MarkedYamlOwned {
                        span: Span {
                            start: Marker {
                                index: 67,
                                line: 5,
                                col: 13,
                            },
                            end: Marker {
                                index: 68,
                                line: 5,
                                col: 14,
                            },
                        },
                        data: Value(
                            Integer(
                                1,
                            ),
                        ),
                    },
                    right: MarkedYamlOwned {
                        span: Span {
                            start: Marker {
                                index: 244,
                                line: 17,
                                col: 13,
                            },
                            end: Marker {
                                index: 245,
                                line: 17,
                                col: 14,
                            },
                        },
                        data: Value(
                            Integer(
                                2,
                            ),
                        ),
                    },
                },
            ]
        "#]]
        .assert_debug_eq(&differences);
    }

    #[test]
    fn identical_elements_win_over_similar_ones_in_dynamic_arrays() {
        // Earlier elements used to greedily claim the most similar right element,
        // stealing it from a later element that was identical to it.
        let left = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        env:
          - name: K8S_POD_NAME
            valueFrom:
              fieldRef:
                fieldPath: metadata.name
          - name: POSTGRES_APP_DB
            value: organisations
        "#})
        .unwrap();

        let right = saphyr::MarkedYamlOwned::load_from_str(indoc! {r#"
        env:
          - name: POSTGRES_APP_DB
            value: organisations
        "#})
        .unwrap();

        let mut ctx = Context::new();
        ctx.array_ordering = ArrayOrdering::Dynamic;
        let differences = diff(ctx, &left[0], &right[0]);

        let summary: Vec<String> = differences
            .iter()
            .map(|d| match d {
                Difference::Added { path, .. } => format!("added {path}"),
                Difference::Removed { path, .. } => format!("removed {path}"),
                Difference::Changed { path, .. } => format!("changed {path:?}"),
                Difference::Moved {
                    original_path,
                    new_path,
                } => format!("moved {original_path} -> {new_path}"),
            })
            .collect();

        assert_eq!(summary, vec!["removed .env[0]", "moved .env[1] -> .env[0]"]);
    }
}
