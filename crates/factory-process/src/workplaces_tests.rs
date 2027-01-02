//! Real folders with a `.git` as git writes it, and no git: what it would
//! answer is given.
use super::*;

const SKIP: &[&str] = &[".git", "target"];

struct Ground {
    base: PathBuf,
    places: Workplaces,
}

impl Ground {
    /// A repository with two scopes in it, `shop` and `bank`.
    fn new() -> Self {
        let base =
            std::env::temp_dir().join(format!("factory-workplaces-{}", uuid::Uuid::new_v4()));
        for folder in [
            "repo/.git",
            "repo/shop/src",
            "repo/shop/docs",
            "repo/bank/books",
        ] {
            std::fs::create_dir_all(base.join(folder)).unwrap();
        }
        Self {
            base: base.canonicalize().unwrap(),
            places: Workplaces::default(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }

    /// A linked worktree of it, as `git worktree add` leaves one.
    fn worktree(&self, name: &str) -> PathBuf {
        let (own, root) = (self.path("repo/.git/worktrees").join(name), self.path(name));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(root.join("shop/docs")).unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        std::fs::write(root.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
        root
    }

    fn look(&mut self, seen: &[Seen], subjects: &[Subject], now: i64) -> Vec<Asked> {
        self.places.look(Some(seen), subjects, SKIP, at(now))
    }
}

impl Drop for Ground {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.base).ok();
    }
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_900_000_000 + seconds, 0).unwrap()
}

fn who(name: &str) -> Who {
    ("stub".into(), name.into())
}

fn seen(name: &str, folder: &Path, doing: Doing, since: i64) -> Seen {
    Seen {
        who: who(name),
        folder: Some(folder.to_path_buf()),
        programs: Vec::new(),
        doing,
        since: Some(at(since)),
    }
}

fn of(name: &str, scope: &Path) -> Subject {
    Subject {
        who: who(name),
        scope: scope.to_path_buf(),
        worktree: None,
    }
}

fn changed(list: &[(&str, i64)]) -> Vec<ChangedFolder> {
    list.iter()
        .map(|(name, when)| ChangedFolder {
            name: (*name).into(),
            changed_at: Some(at(*when)),
        })
        .collect()
}

fn place(folder: &str, when: i64, last: bool) -> Result<Workplace, NoPlace> {
    Ok(Workplace {
        folder: folder.into(),
        at: Some(at(when)),
        last,
    })
}

#[test]
fn a_change_made_while_it_worked_is_its_place_and_stays_so_when_it_is_done() {
    let mut ground = Ground::new();
    let shop = ground.path("repo/shop");
    let subjects = [of("a", &shop)];
    let asked = ground.look(&[seen("a", &shop, Doing::Resting, 0)], &subjects, 0);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        (asked[0].question.checkout.clone(), asked[0].question.linked),
        (ground.path("repo"), false)
    );
    assert_eq!(asked[0].question.scope, Path::new("shop"));
    // Somebody left this behind long ago.
    ground.places.answer(&asked[0], &changed(&[("src", -500)]));
    assert_eq!(ground.places.place(&who("a")), Err(NoPlace::NoneSeen));
    assert!(
        ground
            .look(&[seen("a", &shop, Doing::Resting, 0)], &subjects, 10)
            .is_empty(),
        "nobody worked: git is left alone"
    );

    // A person changes something while it rests, and then it starts to work.
    let asked = ground.look(&[seen("a", &shop, Doing::Working, 20)], &subjects, 24);
    ground.places.answer(&asked[0], &changed(&[("src", 15)]));
    assert_eq!(
        ground.places.place(&who("a")),
        Err(NoPlace::NoneSeen),
        "that was not its work"
    );
    let asked = ground.look(&[seen("a", &shop, Doing::Working, 20)], &subjects, 32);
    ground
        .places
        .answer(&asked[0], &changed(&[("src", 15), ("docs", 27)]));
    assert_eq!(ground.places.place(&who("a")), place("docs", 27, false));

    // Done, and committed.
    let asked = ground.look(&[seen("a", &shop, Doing::Resting, 36)], &subjects, 40);
    ground.places.answer(&asked[0], &changed(&[("src", 15)]));
    assert_eq!(
        ground.places.place(&who("a")),
        place("docs", 27, true),
        "the last place known, with its age"
    );
    assert_eq!(
        ground
            .look(&[seen("a", &shop, Doing::Resting, 36)], &subjects, 48)
            .len(),
        0
    );
}

#[test]
fn two_at_work_in_one_checkout_are_not_told_apart_and_one_alone_is() {
    let mut ground = Ground::new();
    let (shop, bank) = (ground.path("repo/shop"), ground.path("repo/bank"));
    let subjects = [of("a", &shop), of("b", &shop)];
    let both = [
        seen("a", &shop, Doing::Working, 0),
        seen("b", &shop, Doing::Working, 0),
    ];
    let asked = ground.look(&both, &subjects, 1);
    assert_eq!(asked.len(), 1, "one checkout is one question");
    ground.places.answer(&asked[0], &[]);
    let asked = ground.look(&both, &subjects, 10);
    ground.places.answer(&asked[0], &changed(&[("src", 5)]));
    assert_eq!(ground.places.place(&who("a")), Err(NoPlace::Shared));
    assert_eq!(ground.places.place(&who("b")), Err(NoPlace::Shared));

    // One of them rests before the next change.
    let one = [
        seen("a", &shop, Doing::Working, 0),
        seen("b", &shop, Doing::Resting, 12),
    ];
    let asked = ground.look(&one, &subjects, 20);
    ground
        .places
        .answer(&asked[0], &changed(&[("src", 5), ("docs", 17)]));
    assert_eq!(ground.places.place(&who("a")), place("docs", 17, false));
    assert_eq!(ground.places.place(&who("b")), Err(NoPlace::Shared));

    // Somebody in the folder of another scope is not in the way, and one
    // above both of them is. Nobody has to know whose session that is.
    let neighbour = [
        seen("a", &shop, Doing::Working, 0),
        seen("x", &bank, Doing::Working, 0),
    ];
    let asked = ground.look(&neighbour, &subjects[..1], 30);
    ground
        .places
        .answer(&asked[0], &changed(&[("docs", 17), ("src", 25)]));
    assert_eq!(ground.places.place(&who("a")), place("src", 25, false));
    let above = [
        seen("a", &shop, Doing::Working, 0),
        seen("x", &ground.path("repo"), Doing::Unknown, 0),
    ];
    let asked = ground.look(&above, &subjects[..1], 40);
    ground
        .places
        .answer(&asked[0], &changed(&[("docs", 35), ("src", 25)]));
    assert_eq!(
        ground.places.place(&who("a")),
        place("src", 25, false),
        "nobody knows what the other one does"
    );
}

/// What a session did between two looks counts as well.
#[test]
fn one_that_worked_between_two_looks_could_have_done_it() {
    let mut ground = Ground::new();
    let shop = ground.path("repo/shop");
    let subjects = [of("a", &shop)];
    let looks = |b: i64| {
        [
            seen("a", &shop, Doing::Working, 0),
            seen("b", &shop, Doing::Resting, b),
        ]
    };
    let asked = ground.look(&looks(0), &subjects, 10);
    ground.places.answer(&asked[0], &[]);
    let asked = ground.look(&looks(18), &subjects, 20);
    ground.places.answer(&asked[0], &changed(&[("src", 15)]));
    assert_eq!(ground.places.place(&who("a")), Err(NoPlace::Shared));
}

#[test]
fn a_worktree_it_made_itself_is_found_by_its_programs() {
    let mut ground = Ground::new();
    let (shop, tree) = (ground.path("repo/shop"), ground.worktree("tree"));
    let subjects = [of("a", &shop)];
    // It stays in the scope's folder, and only its programs go to the worktree.
    let there = |programs: &[PathBuf]| {
        [Seen {
            programs: programs.to_vec(),
            ..seen("a", &shop, Doing::Working, 0)
        }]
    };
    let of_tree = |asked: &[Asked]| asked.iter().find(|a| a.question.checkout == tree).cloned();
    assert!(
        of_tree(&ground.look(&there(&[tree.clone()]), &subjects, 10)).is_none(),
        "one look may be passing by"
    );
    let asked = of_tree(&ground.look(&there(&[tree.clone()]), &subjects, 20)).unwrap();
    assert!(asked.question.linked && asked.question.branch.is_none());
    ground
        .places
        .answer(&asked, &changed(&[("src", 5), ("docs", 15)]));
    assert_eq!(
        ground.places.place(&who("a")),
        place("docs", 15, false),
        "what was there before it came is not counted"
    );
    assert_eq!(ground.places.touched(&who("a")), Vec::<String>::new());
    // No program is there now, and it is still the worktree it works in.
    let asked = of_tree(&ground.look(&there(&[]), &subjects, 30)).unwrap();
    ground
        .places
        .answer(&asked, &changed(&[("src", 28), ("docs", 15)]));
    assert_eq!(ground.places.place(&who("a")), place("src", 28, false));
    assert_eq!(ground.places.touched(&who("a")), ["docs"]);

    // Another one's program is there as well: from now on nobody can tell.
    let guest = Seen {
        programs: vec![tree.clone()],
        ..seen("b", &ground.path("repo/bank"), Doing::Working, 0)
    };
    let [own] = there(&[]);
    let asked = of_tree(&ground.look(&[own, guest], &subjects, 40)).unwrap();
    ground
        .places
        .answer(&asked, &changed(&[("src", 28), ("docs", 35)]));
    assert_eq!(
        ground.places.place(&who("a")),
        place("src", 28, false),
        "it keeps the place that was its own"
    );
}

#[test]
fn a_worktree_made_while_it_worked_is_its_own_from_the_start() {
    let mut ground = Ground::new();
    let shop = ground.path("repo/shop");
    let tree = ground.worktree("new");
    let made = std::fs::File::options()
        .append(true)
        .open(tree.join(".git"))
        .unwrap();
    made.set_modified(at(20).into()).unwrap();
    let subjects = [of("a", &shop)];
    let first = ground.look(&[seen("a", &shop, Doing::Working, 0)], &subjects, 1);
    ground.places.answer(&first[0], &[]);
    // It made the worktree and changed something there, all since that look.
    let there = Seen {
        programs: vec![tree.clone()],
        ..seen("a", &shop, Doing::Working, 0)
    };
    let asked = ground.look(&[there.clone()], &subjects, 60);
    let about = asked
        .iter()
        .find(|a| a.question.checkout == tree)
        .expect("nobody else can be passing by there");
    ground.places.answer(about, &changed(&[("docs", 30)]));
    assert_eq!(ground.places.place(&who("a")), place("docs", 30, false));

    // To a session that began later it is a worktree like any other.
    let late = Seen {
        programs: vec![tree.clone()],
        ..seen("b", &shop, Doing::Working, 40)
    };
    let asked = ground.look(&[late], &[of("b", &shop)], 70);
    assert!(asked.iter().all(|a| a.question.checkout != tree));
}

#[test]
fn a_worktree_of_another_repository_and_somebody_elses_run_are_not_its_checkout() {
    let mut ground = Ground::new();
    let (shop, tree) = (ground.path("repo/shop"), ground.worktree("run"));
    let other = ground.path("other");
    std::fs::create_dir_all(other.join(".git")).unwrap();
    let owner = Subject {
        worktree: Some((tree.clone(), "task".into())),
        ..of("owner", &shop)
    };
    let guest = Seen {
        programs: vec![tree.clone(), other.clone()],
        ..seen("guest", &shop, Doing::Working, 0)
    };
    let all = [guest, seen("owner", &tree, Doing::Working, 0)];
    for now in [10, 20] {
        let asked = ground.look(&all, &[of("guest", &shop), owner.clone()], now);
        let roots: Vec<_> = asked
            .iter()
            .map(|a| (a.question.checkout.clone(), a.who.clone()))
            .collect();
        assert_eq!(
            roots,
            [
                (ground.path("repo"), vec![who("guest")]),
                (tree.clone(), vec![who("owner")])
            ]
        );
        // Its own worktree is its own, whoever looks in and whenever it was.
        let of_run = asked
            .iter()
            .find(|a| a.question.branch.as_deref() == Some("task"))
            .unwrap();
        ground.places.answer(of_run, &changed(&[("docs", -900)]));
    }
    assert_eq!(
        ground.places.place(&who("owner")),
        place("docs", -900, false)
    );
    assert_eq!(ground.places.place(&who("guest")), Err(NoPlace::NoneSeen));
}

#[test]
fn a_worktree_that_is_gone_is_only_the_last_place_known() {
    let mut ground = Ground::new();
    let (shop, tree) = (ground.path("repo/shop"), ground.worktree("new"));
    let subjects = [of("a", &shop)];
    let there = Seen {
        programs: vec![tree.clone()],
        ..seen("a", &shop, Doing::Working, 0)
    };
    for now in [1, 10] {
        for asked in ground.look(&[there.clone()], &subjects, now) {
            let here = asked.question.checkout == tree;
            ground
                .places
                .answer(&asked, &changed(if here { &[("docs", 8)] } else { &[] }));
        }
    }
    assert_eq!(ground.places.place(&who("a")), place("docs", 8, false));
    std::fs::remove_dir_all(&tree).unwrap();
    ground.look(&[seen("a", &shop, Doing::Resting, 12)], &subjects, 20);
    assert_eq!(ground.places.place(&who("a")), place("docs", 8, true));
    assert!(ground.places.touched(&who("a")).is_empty());
    // And where it really is counts again.
    ground.look(
        &[seen("a", &shop.join("src"), Doing::Resting, 12)],
        &subjects,
        30,
    );
    assert_eq!(ground.places.place(&who("a")), place("src", 30, false));
}

#[test]
fn what_changed_in_a_checkout_before_it_came_there_is_not_its_work() {
    let mut ground = Ground::new();
    let (shop, tree) = (ground.path("repo/shop"), ground.worktree("old"));
    let subjects = [of("a", &shop)];
    let first = ground.look(&[seen("a", &shop, Doing::Working, 0)], &subjects, 1);
    ground.places.answer(&first[0], &[]);
    // It goes there itself, at work all the time.
    let moved = [seen("a", &tree.join("shop"), Doing::Working, 0)];
    let about = |asked: Vec<Asked>| {
        asked
            .into_iter()
            .find(|a| a.question.checkout == tree)
            .unwrap()
    };
    let asked = about(ground.look(&moved, &subjects, 500));
    ground.places.answer(&asked, &changed(&[("docs", 100)]));
    assert_eq!(ground.places.place(&who("a")), Err(NoPlace::NoneSeen));
    let asked = about(ground.look(&moved, &subjects, 510));
    ground.places.answer(&asked, &changed(&[("docs", 505)]));
    assert_eq!(ground.places.place(&who("a")), place("docs", 505, false));
    // Back in its own folder, its change there stays its place, and what it
    // changes there again is found.
    let asked = about(ground.look(&[seen("a", &shop, Doing::Working, 0)], &subjects, 520));
    ground
        .places
        .answer(&asked, &changed(&[("docs", 505), ("src", 512)]));
    assert_eq!(ground.places.place(&who("a")), place("src", 512, false));
}

#[test]
fn one_that_rests_without_saying_since_when_has_not_worked_since() {
    let mut ground = Ground::new();
    let shop = ground.path("repo/shop");
    let subjects = [of("a", &shop)];
    let idle = Seen {
        since: None,
        ..seen("b", &shop, Doing::Resting, 0)
    };
    for (now, when) in [(1, -50), (10, 5)] {
        let asked = ground.look(
            &[seen("a", &shop, Doing::Working, 0), idle.clone()],
            &subjects,
            now,
        );
        ground.places.answer(&asked[0], &changed(&[("src", when)]));
    }
    assert_eq!(ground.places.place(&who("a")), place("src", 5, false));
}

#[test]
fn a_repository_of_its_own_below_the_scope_is_a_folder_of_it() {
    let mut ground = Ground::new();
    let inner = ground.path("repo/shop/src/app");
    std::fs::create_dir_all(inner.join(".git")).unwrap();
    std::fs::create_dir_all(inner.join("lib")).unwrap();
    let subjects = [of("a", &ground.path("repo/shop"))];
    ground.look(
        &[seen("a", &inner.join("lib"), Doing::Working, 0)],
        &subjects,
        1,
    );
    assert_eq!(ground.places.place(&who("a")), place("src", 1, false));
}

#[test]
fn without_a_change_the_folder_it_is_in_counts_and_then_the_last_one_known() {
    let mut ground = Ground::new();
    let (shop, tree) = (ground.path("repo/shop"), ground.worktree("run"));
    let run = Subject {
        worktree: Some((tree.clone(), "task".into())),
        ..of("a", &shop)
    };
    let in_docs = Seen {
        programs: vec![tree.join("target"), tree.join("shop/docs")],
        ..seen("a", &tree, Doing::Working, 0)
    };
    let asked = ground.look(
        &[seen("a", &tree, Doing::Working, 0)],
        std::slice::from_ref(&run),
        10,
    );
    assert_eq!(
        ground.places.place(&who("a")),
        Err(NoPlace::NoneSeen),
        "git was not asked yet"
    );
    ground.places.answer(&asked[0], &[]);
    assert_eq!(ground.places.place(&who("a")), Err(NoPlace::NothingChanged));
    ground.look(&[in_docs.clone()], std::slice::from_ref(&run), 20);
    assert_eq!(ground.places.place(&who("a")), place("docs", 20, false));
    ground.look(
        &[Seen {
            programs: Vec::new(),
            ..in_docs.clone()
        }],
        std::slice::from_ref(&run),
        30,
    );
    assert_eq!(ground.places.place(&who("a")), place("docs", 20, true));
    // At rest, a program left running says nothing of where it works.
    let server = Seen {
        programs: vec![tree.join("shop/src")],
        doing: Doing::Resting,
        since: Some(at(35)),
        ..in_docs
    };
    let asked = ground.look(&[server], std::slice::from_ref(&run), 40);
    assert_eq!(ground.places.place(&who("a")), place("docs", 20, true));
    ground.places.answer(&asked[0], &changed(&[("src", 33)]));
    assert_eq!(
        ground.places.place(&who("a")),
        place("src", 33, false),
        "a change says more than all of it"
    );
}

#[test]
fn a_scope_in_no_repository_has_only_the_folder_a_session_is_in() {
    let mut ground = Ground::new();
    let plain = ground.path("plain");
    std::fs::create_dir_all(plain.join("notes")).unwrap();
    let subjects = [of("a", &plain), of("b", &plain), of("c", &plain)];
    let asked = ground.look(
        &[
            seen("a", &plain.join("notes"), Doing::Resting, 0),
            seen("b", &plain, Doing::Working, 0),
        ],
        &subjects,
        10,
    );
    assert!(asked.is_empty());
    assert_eq!(ground.places.place(&who("a")), place("notes", 10, false));
    assert_eq!(ground.places.place(&who("b")), Err(NoPlace::NotObserved));
    assert_eq!(
        ground.places.place(&who("c")),
        Err(NoPlace::NotObserved),
        "nobody saw its session"
    );
}

#[test]
fn a_question_git_did_not_answer_is_put_again_and_loses_nothing() {
    let mut ground = Ground::new();
    let shop = ground.path("repo/shop");
    let subjects = [of("a", &shop)];
    let asked = ground.look(&[seen("a", &shop, Doing::Working, 0)], &subjects, 1);
    ground.places.answer(&asked[0], &[]);
    assert_eq!(
        ground
            .look(&[seen("a", &shop, Doing::Working, 0)], &subjects, 10)
            .len(),
        1,
        "and no answer comes"
    );
    assert_eq!(
        ground
            .look(&[seen("a", &shop, Doing::Resting, 12)], &subjects, 20)
            .len(),
        1,
        "and again none"
    );
    let asked = ground.look(&[seen("a", &shop, Doing::Resting, 12)], &subjects, 25);
    ground.places.answer(&asked[0], &changed(&[("src", 7)]));
    assert_eq!(ground.places.place(&who("a")), place("src", 7, false));
    assert!(ground
        .look(&[seen("a", &shop, Doing::Resting, 12)], &subjects, 30)
        .is_empty());
    // Who is gone is forgotten.
    ground.look(&[], &[], 40);
    assert_eq!(ground.places.place(&who("a")), Err(NoPlace::NotObserved));
}

/// Nobody says which sessions there are: a worktree Factory made is still its
/// run's, and in any other checkout nothing is anybody's until they are seen.
#[test]
fn while_nobody_can_be_seen_only_factorys_worktrees_are_asked_about() {
    let mut ground = Ground::new();
    let (shop, tree) = (ground.path("repo/shop"), ground.worktree("run"));
    let run = Subject {
        worktree: Some((tree.clone(), "task".into())),
        ..of("run", &shop)
    };
    let subjects = [run, of("a", &shop)];
    let both = [
        seen("a", &shop, Doing::Working, 0),
        seen("x", &shop, Doing::Working, 0),
    ];
    let asked = ground.look(&both, &subjects, 1);
    asked
        .iter()
        .for_each(|asked| ground.places.answer(asked, &[]));

    let asked = ground.places.look(None, &subjects, SKIP, at(10));
    assert_eq!(
        asked
            .iter()
            .map(|a| &a.question.checkout)
            .collect::<Vec<_>>(),
        [&tree]
    );
    ground.places.answer(&asked[0], &changed(&[("docs", 5)]));
    assert_eq!(ground.places.place(&who("run")), place("docs", 5, false));

    // The stranger worked meanwhile, so what changed then may be theirs.
    let after = [
        seen("a", &shop, Doing::Working, 0),
        seen("x", &shop, Doing::Resting, 15),
    ];
    let asked = ground.look(&after, &subjects, 20);
    let of_shop = asked.iter().find(|a| a.question.branch.is_none()).unwrap();
    ground.places.answer(of_shop, &changed(&[("src", 12)]));
    assert_eq!(ground.places.place(&who("a")), Err(NoPlace::Shared));
}
