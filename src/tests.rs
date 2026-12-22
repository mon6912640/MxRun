use super::*;
use store::{Action, Item, seed_items};

/// The row menu is derived, not hand-written twice (`row_menu`), so an entry
/// that cannot work for a row is **absent** rather than present-and-useless.
#[test]
fn row_menu_only_offers_what_works_for_that_row() {
    let full = row_menu(RowKind::Result, true, true);
    assert_eq!(
        full,
        vec![
            MenuAction::Edit,
            MenuAction::Delete,
            MenuAction::Reveal,
            MenuAction::Properties,
            MenuAction::CopyCommand,
        ]
    );
    // A 内建动作 ("显示桌面"): no command line to copy, no file to show
    // properties for.
    let builtin = row_menu(RowKind::Result, false, false);
    assert_eq!(
        builtin,
        vec![MenuAction::Edit, MenuAction::Delete, MenuAction::Reveal]
    );
    // A URL: a command line exists, a property sheet does not — which is why
    // 属性 is gated on the path *existing*, not on the target being a string.
    let url = row_menu(RowKind::Result, true, false);
    assert!(url.contains(&MenuAction::CopyCommand));
    assert!(!url.contains(&MenuAction::Properties));
    // Both lists offer the same set today; the parameter exists for future
    // divergence and this assertion is what would notice it.
    assert_eq!(row_menu(RowKind::Manager, true, true), full);
    // Every entry carries its shortcut in the label — discovery is the whole
    // reason these entries exist.
    for a in &full {
        assert!(!a.label().is_empty());
    }
    let mut labels: Vec<&str> = full.iter().map(|a| a.label()).collect();
    labels.sort_unstable();
    let before = labels.len();
    labels.dedup();
    assert_eq!(labels.len(), before, "two entries share a label");
}

/// Build an indexed item the way `rebuild_index` does, without egui.
fn index_for(item: Item) -> Indexed {
    let base = item.haystack();
    Indexed {
        title_chars: item.title.chars().count(),
        keywords_lower: item.keywords.iter().map(|k| k.to_lowercase()).collect(),
        searchable: base.to_lowercase(),
        item,
        frec_bonus: 0.0,
        last_used: 0,
        launches: 0,
    }
}

#[test]
fn qq_digit_uses_the_previous_order_and_respects_a_new_match() {
    let mut items = seed_items().into_iter();
    let mut shortcut = |name: &str| {
        let mut item = items.next().unwrap();
        item.title = name.into();
        item.keywords = vec![name.into()];
        index_for(item)
    };
    let rows = [shortcut("QQ音乐"), shortcut("QQ")];
    let previous = rank_all(&rows, "qq", MAX_ROWS);
    assert_eq!(previous[0].0, "QQ");
    assert_eq!(previous[1].0, "QQ音乐");
    assert_eq!(
        digit_verdict("qq2", "qq", previous.len(), 0, false),
        DigitVerdict::Run(1)
    );
    assert_ne!(
        digit_verdict("qq2", "qq", previous.len(), 1, false),
        DigitVerdict::Run(1)
    );
}

#[test]
#[ignore = "manual search timing on deterministic synthetic data"]
fn search_timing() {
    let seed = seed_items().into_iter().next().unwrap();
    let rows: Vec<_> = (0..1000)
        .map(|i| {
            let mut item = seed.clone();
            item.title = format!("应用 {i} - Tool {i}");
            item.keywords = vec![format!("app{i}")];
            index_for(item)
        })
        .collect();
    let mut samples = Vec::new();
    for _ in 0..11 {
        let started = std::time::Instant::now();
        for query in ["a", "ap", "app42", "工具", "tool", "xyz", "应用"] {
            std::hint::black_box(rank_all(&rows, query, MAX_ROWS));
        }
        samples.push(started.elapsed().as_micros());
    }
    samples.sort_unstable();
    eprintln!("1000 items / 7 queries: median {} us", samples[5]);
}

/// The launch counter is what fills the right-hand side of a row.
#[test]
fn launch_label_hides_zero_and_counts_the_rest() {
    assert_eq!(launch_label(0), None, "unused rows stay clean");
    assert_eq!(launch_label(1).as_deref(), Some("启动 1 次"));
    assert_eq!(launch_label(42).as_deref(), Some("启动 42 次"));
}

/// Imported rows carry no description, so the second line falls back to
/// what the item actually runs — otherwise half the row is blank.
/// Diagnostic, not a test: rank a fixed query list against a *copy* of a real
/// database and print the rows. This is how the "search noise" question gets
/// answered with numbers.
///
/// ```text
/// mkdir %TEMP%\diag  &  copy %APPDATA%\MxRun\mxrun.redb %TEMP%\diag\
/// set MXRUN_DIAG_DIR=%TEMP%\diag
/// cargo test -- --ignored --nocapture diag_ranking
/// ```
#[test]
#[ignore = "diagnostic: needs MXRUN_DIAG_DIR pointing at a copied data directory"]
fn diag_ranking() {
    let Ok(dir) = std::env::var("MXRUN_DIAG_DIR") else {
        eprintln!("set MXRUN_DIAG_DIR to a directory holding a copied mxrun.redb");
        return;
    };
    let mut store = Store::open_at(std::path::PathBuf::from(&dir)).expect("open copy");
    let items = index_items(store.load_items().unwrap_or_default(), &mut store);
    let queries: Vec<String> = std::env::var("MXRUN_DIAG_QUERIES")
        .map(|s| s.split(',').map(|q| q.trim().to_string()).collect())
        .unwrap_or_else(|_| {
            [
                "c", "a", "e", "s", "ch", "chr", "ch", "计算", "jsj", "py", "st", "se",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect()
        });
    println!("\n=== {} items ===", items.len());
    // `MXRUN_DIAG_DUPES=1` answers a different question: which items share a
    // title (the shape that showed two identical `Settings` rows).
    if std::env::var_os("MXRUN_DIAG_DUPES").is_some() {
        let mut by_title: std::collections::HashMap<String, Vec<&Indexed>> =
            std::collections::HashMap::new();
        for it in &items {
            by_title
                .entry(it.item.title.trim().to_lowercase())
                .or_default()
                .push(it);
        }
        let mut dupes: Vec<_> = by_title.iter().filter(|(_, v)| v.len() > 1).collect();
        dupes.sort_by_key(|(t, _)| (*t).clone());
        println!("\n-- titles appearing more than once: {} --", dupes.len());
        for (title, group) in dupes {
            println!("{title:?}");
            for it in group {
                println!(
                    "    id={:<44} provider={:<10} target={}",
                    truncate_chars(&it.item.id, 42),
                    it.item.source.provider,
                    truncate_chars(it.item.icon_target().unwrap_or("(none)"), 56)
                );
            }
        }
        return;
    }
    for q in queries {
        let raw = {
            let pattern = Pattern::parse(&q, CaseMatching::Ignore, Normalization::Smart);
            let mut matcher = Matcher::new(Config::DEFAULT);
            let mut buf: Vec<char> = Vec::new();
            let mut idx: Vec<u32> = Vec::new();
            items
                .iter()
                .enumerate()
                .filter(|(i, it)| {
                    rank_item(*i, it, &q, &pattern, &mut matcher, &mut buf, &mut idx).is_some()
                })
                .count()
        };
        let strong = {
            let toks: Vec<&str> = vec![];
            let _ = toks;
            let pattern = Pattern::parse(&q, CaseMatching::Ignore, Normalization::Smart);
            let mut matcher = Matcher::new(Config::DEFAULT);
            let mut buf: Vec<char> = Vec::new();
            let mut idx: Vec<u32> = Vec::new();
            items
                .iter()
                .enumerate()
                .filter(|(i, it)| {
                    rank_item(*i, it, &q, &pattern, &mut matcher, &mut buf, &mut idx)
                        .is_some_and(|sc| sc.strong)
                })
                .count()
        };
        let shown = rank_all(&items, &q, 8);
        println!(
            "\nquery {q:?}  (matched {raw}, token-start {strong}, shown {})",
            shown.len()
        );
        for (i, (title, score, sc_strong)) in shown.iter().enumerate() {
            println!(
                "   {}. {:<28} {score:>8.1} {:<8} {}",
                i + 1,
                truncate_chars(title, 26),
                if *sc_strong { "start" } else { "fuzzy" },
                target_of(&items, title)
            );
        }
    }
}

/// Which file an item points at (for the ranking diagnostic).
fn target_of(items: &[Indexed], title: &str) -> String {
    items
        .iter()
        .find(|it| it.item.title == title)
        .and_then(|it| it.item.icon_target())
        .map(|t| truncate_chars(t, 58))
        .unwrap_or_default()
}

/// The short-query rule rests on one predicate, so pin it down.
#[test]
fn token_start_rule() {
    let hay = "character map 系统应用 charmap";
    assert!(is_token_start(hay, "c"));
    assert!(is_token_start(hay, "ch"));
    assert!(is_token_start(hay, "cha"), "prefix of the first word");
    // Not a word start — and this is the case the rule exists for:
    // "character" is c-h-a-r, so `chr` is a *scattered* match. It still
    // scores as a fuzzy hit, it just is not a "starts with".
    assert!(!is_token_start(hay, "chr"));
    assert!(is_token_start(hay, "map"), "prefix of a later word");
    assert!(is_token_start(hay, "系统"), "a CJK title is one word");
    assert!(
        !is_token_start(hay, "ar"),
        "inside a word is not a word start"
    );
    assert!(!is_token_start(hay, "racter"));
    assert!(!is_token_start(hay, ""), "an empty query matches nothing");
    // Pinyin syllables are separate tokens, so initials keep working:
    // `计算器` becomes "计算器 calc jisuanqi jsq", where `j` is a word start.
    let pinyin = "计算器 calc jisuanqi jsq";
    assert!(is_token_start(pinyin, "j"));
    assert!(is_token_start(pinyin, "js"));
    assert!(is_token_start(pinyin, "calc"));
    assert!(!is_token_start(pinyin, "sj"));
}

/// Windows reports both Ctrl and the cross-platform command modifier.
#[test]
fn windows_ctrl_digit_is_consumed_once() {
    let ctx = egui::Context::default();
    let modifiers = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
    let input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: Key::Num2,
            physical_key: Some(Key::Num2),
            pressed: true,
            repeat: false,
            modifiers,
        }],
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        assert_eq!(consume_digit(ui.ctx()), Some(1));
        assert_eq!(consume_digit(ui.ctx()), None);
    });
    output.textures_delta.clear();
}

/// Shift+2 must still type the file-search prefix even when row 2 exists.
#[test]
fn shift_digits_are_text_not_commands() {
    use egui::Modifiers;
    // A bare digit: typeable, and (with an empty box) a row selector.
    assert!(!modifier_is_clean_digit_command(&Modifiers::NONE));
    // Shift+2 / Shift+3 / Shift+1 produce `@`, `#`, `!`: text, never a row.
    assert!(!modifier_is_clean_digit_command(&Modifiers::SHIFT));
    assert!(!modifier_is_clean_digit_command(
        &(Modifiers::CTRL | Modifiers::SHIFT)
    ));
    assert!(!modifier_is_clean_digit_command(
        &(Modifiers::ALT | Modifiers::SHIFT)
    ));
    assert!(!modifier_is_clean_digit_command(&Modifiers::COMMAND));
    // The two AltRun-intended forms still count.
    assert!(modifier_is_clean_digit_command(&Modifiers::CTRL));
    let windows_ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    assert!(modifier_is_clean_digit_command(&windows_ctrl));
    assert!(!modifier_is_clean_digit_command(&(windows_ctrl | Modifiers::SHIFT)));
    assert!(modifier_is_clean_digit_command(&Modifiers::ALT));
}

/// The `@` row builder must keep rows and their index list in step, and must
/// not accumulate across rebuilds.
///
/// This is the regression test for a real crash: `build_file_rows` used to
/// *push* onto `results` while `refresh_search` cleared it, so typing
/// `@ever` left indices from the previous 40-hit answer in a 7-row list and
/// the renderer panicked with `the len is 7 but the index is 7`, killing the
/// process (user report, 2026-09-19).
#[test]
fn file_rows_and_scores_stay_in_step() {
    let hit = |name: &str| filesearch::FileHit {
        path: format!(r"D:\files\{name}"),
        is_dir: false,
        modified: 1_700_000_000,
    };
    let opened = std::collections::HashMap::new();

    // A wide answer…
    let wide: Vec<filesearch::FileHit> = (0..40).map(|i| hit(&format!("a{i}.txt"))).collect();
    let (rows, scores) = file_rows_for(&wide, &opened);
    assert_eq!(rows.len(), 40);
    assert_eq!(scores.len(), rows.len(), "one score per row");
    assert!(
        scores.iter().all(|sc| sc.idx < rows.len()),
        "indices in range"
    );

    // …followed by a narrow one: every index must point into the *new* rows.
    let narrow: Vec<filesearch::FileHit> = (0..7).map(|i| hit(&format!("b{i}.txt"))).collect();
    let (rows, scores) = file_rows_for(&narrow, &opened);
    assert_eq!(rows.len(), 7);
    assert_eq!(scores.len(), 7, "no leftovers from the previous answer");
    for sc in &scores {
        assert!(
            sc.idx < rows.len(),
            "index {} would panic on a {}-row list",
            sc.idx,
            rows.len()
        );
    }
    // The row content follows the hits, and the open-count is carried in.
    assert!(
        rows[0].item.title.starts_with('b'),
        "new hits, not old ones"
    );

    let mut opened = std::collections::HashMap::new();
    opened.insert(r"D:\files\b3.txt".to_string(), 5u32);
    let (rows, _) = file_rows_for(&narrow, &opened);
    assert_eq!(rows[3].launches, 5, "opened-before count reaches the row");
    assert_eq!(rows[0].launches, 0);

    // An empty answer is a valid, empty pair.
    let (rows, scores) = file_rows_for(&[], &opened);
    assert!(rows.is_empty() && scores.is_empty());
}

/// The prefix table is the one place that decides which mode the box is in,
/// so its rules are pinned down here: only a **leading** character counts,
/// and each mode strips exactly its own prefix.
#[test]
fn prefix_rules() {
    assert_eq!(Prefix::of("=1+2"), Some(Prefix::Calc));
    assert_eq!(
        Prefix::of("  =1+2"),
        Some(Prefix::Calc),
        "leading space forgiven"
    );
    assert_eq!(Prefix::of("@report"), Some(Prefix::Files));
    assert_eq!(Prefix::of("report"), None);
    assert_eq!(Prefix::of(""), None);
    // `#` is a suffix, not a mode: `b#3` stays an ordinary search.
    assert_eq!(Prefix::of("b#3"), None);
    assert_eq!(Prefix::RowSelector.label(), "按序号选行");

    assert_eq!(Prefix::Calc.strip("  = 1 + 2 "), "1 + 2");
    assert_eq!(Prefix::Files.strip("@report"), "report");
    assert_eq!(Prefix::Files.strip("@"), "");
    assert_eq!(Prefix::Files.strip("  @  季度报告 "), "季度报告");

    assert!(is_calc_mode("=2*3"));
    assert!(!is_calc_mode("@2*3"), "a file query is not a calculation");
    assert!(is_file_mode("@报告"));
    assert!(!is_file_mode("=1+2"));
    assert!(!is_file_mode("报告"));
    // A `@` that is not leading is just text.
    assert!(!is_file_mode("mail@example.com"));

    assert!(Prefix::Calc.hint().starts_with("计算器"));
    assert!(Prefix::Files.hint().contains("Ctrl+Enter"));
}

/// The exclusion list is stored `;`-separated but edited one per line, and
/// pasting either shape has to work.
#[test]
fn exclusion_list_round_trips() {
    let list: Vec<String> = vec![r"\node_modules\".into(), r"\.git\".into()];
    let stored = join_exclusions(&list);
    assert_eq!(stored, r"\node_modules\;\.git\");
    assert_eq!(split_exclusions(&stored), list, "semicolons split it");
    assert_eq!(
        split_exclusions(&exclusions_for_edit(&list)),
        list,
        "and so do line breaks"
    );
    // Blank lines and stray spaces are dropped, not stored as patterns.
    assert_eq!(
        split_exclusions("  \n\\a\\  \n\n;\\b\\\n"),
        vec![r"\a\".to_string(), r"\b\".to_string()]
    );
    assert!(split_exclusions("").is_empty());
}

#[test]
fn path_detail_keeps_both_ends() {
    // Short enough: shown complete, no elision at all.
    assert_eq!(folder_of(r"D:\a\report.md"), r"D:\a");
    let medium = r"D:\work\MxRun\src\main.rs";
    assert_eq!(
        folder_of(medium),
        r"D:\work\MxRun\src",
        "complete path kept"
    );

    // Past the budget: the drive *and* the immediate parent both survive, the
    // middle is what gets dropped. (The first version kept only the last three
    // parts, which is what the user noticed: "why is the path incomplete?",
    // 2026-09-19.)
    let edge =
        r"R:\roaming\AppData\Local\Google\Chrome\User Data\Default\Network\Persistent\Cookies.db";
    let shown = folder_of(edge);
    assert!(shown.starts_with(r"R:\"), "the drive stays: {shown}");
    assert!(
        shown.ends_with(r"Network\Persistent"),
        "the parent stays: {shown}"
    );
    assert!(
        shown.contains('…'),
        "the middle is what got dropped: {shown}"
    );
    assert!(
        shown.chars().count() <= PATH_DETAIL_CHARS,
        "and it still fits one line: {shown}"
    );

    // A path with nothing to elide in the middle falls back to a tail cut.
    let odd = format!(r"D:\{}", "x".repeat(200));
    assert!(elide_path(&odd, 40).chars().count() <= 40);

    // Empty path: no panic, no output.
    assert_eq!(folder_of(""), "");
}

/// `Health::Broken` is only useful if the check is honest: it must catch a
/// missing target, and must never accuse something it cannot verify.
#[test]
fn health_check_rules() {
    let mk = |effect: Effect| Item {
        id: "t".to_string(),
        title: "t".to_string(),
        subtitle: String::new(),
        keywords: vec![],
        actions: vec![Action {
            label: String::new(),
            effect,
        }],
        arg: Default::default(),
        launch: Default::default(),
        working_dir: None,
        source: Default::default(),
        health: Health::Unknown,
    };

    let here = std::env::current_exe().expect("current exe");
    assert_eq!(
        health_of(&mk(Effect::Open {
            target: here.to_string_lossy().into_owned()
        })),
        Health::Ok
    );
    assert_eq!(
        health_of(&mk(Effect::Open {
            target: r"R:\nowhere\ghost.exe".to_string()
        })),
        Health::Broken
    );
    // Quoted path plus arguments: the path is what counts.
    assert_eq!(
        health_of(&mk(Effect::Run {
            line: format!("\"{}\" --flag", here.display())
        })),
        Health::Ok
    );
    // A bare command, found through PATH.
    assert_eq!(
        health_of(&mk(Effect::Open {
            target: "cmd".to_string()
        })),
        Health::Ok
    );
    // An **unquoted** program path containing spaces, followed by arguments:
    // `python.exe -m pkg` from a shortcut. Calling this 失效 is a false alarm
    // — the task starts fine (measured on the user's own entry, 2026-10-13).
    let python = r"C:\Program Files\Python312\python.exe";
    if std::path::Path::new(python).is_file() {
        assert_eq!(
            health_of(&mk(Effect::Run {
                line: format!("{python} -m frontends.tui_v3")
            })),
            Health::Ok,
            "an unquoted path with spaces must not be cut at the first space"
        );
        assert!(head_token_resolves(&format!(
            "{python} -m frontends.tui_v3"
        )));
        assert!(!head_token_resolves(
            r"C:\Program Files\NoSuchThing\x.exe -m y"
        ));
    }
    assert_eq!(
        health_of(&mk(Effect::Run {
            line: "cmd /k echo hi".to_string()
        })),
        Health::Ok
    );
    // Things with no file behind them are never called broken: shell
    // namespace (UWP apps, CLSIDs), URLs, unexpanded variables.
    for target in [
        r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        "https://example.com",
        r"%WINDIR%\notepad.exe",
    ] {
        assert_eq!(
            health_of(&mk(Effect::Open {
                target: target.to_string()
            })),
            Health::Ok,
            "{target} must not be called broken"
        );
    }
    assert_eq!(
        health_of(&mk(Effect::Builtin {
            verb: BuiltinVerb::HideForegroundWindow
        })),
        Health::Ok
    );
    // A directory is a fine target too (the "open a folder" kind of entry).
    let dir = std::env::temp_dir();
    assert_eq!(
        health_of(&mk(Effect::Open {
            target: dir.to_string_lossy().into_owned()
        })),
        Health::Ok
    );
}

#[test]
fn deleted_when_reads_like_a_person_wrote_it() {
    let now = unix_now_secs();
    assert_eq!(deleted_when(0), "", "no timestamp, nothing to say");
    assert_eq!(deleted_when(now - 5), "5 秒前");
    assert_eq!(deleted_when(now - 120), "2 分钟前");
    assert_eq!(deleted_when(now - 7200), "2 小时前");
    assert_eq!(deleted_when(now - 172_800), "2 天前");
}

/// The "no match → add it" rule and the UWP dedupe share one idea: names are
/// compared case- and whitespace-insensitively.
#[test]
fn row_detail_falls_back_to_the_target() {
    let mut item = Item {
        title: "Steam".into(),
        actions: vec![Action::run(r"C:\Program Files\Steam\Steam.exe -tcp")],
        ..Default::default()
    };
    assert_eq!(row_detail(&item), r"C:\Program Files\Steam\Steam.exe -tcp");
    item.subtitle = "游戏平台".into();
    assert_eq!(row_detail(&item), "游戏平台", "an explicit subtitle wins");

    let long = Item {
        title: "x".into(),
        actions: vec![Action::open("D".repeat(200))],
        ..Default::default()
    };
    assert!(
        row_detail(&long).chars().count() <= 64,
        "long targets are truncated so the row cannot grow sideways"
    );
}

fn score(items: &[Indexed], query: &str) -> Vec<(String, f64)> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();
    let mut idx_buf = Vec::new();
    let mut out: Vec<(String, f64)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            rank_item(i, it, query, &pattern, &mut matcher, &mut buf, &mut idx_buf)
        })
        .map(|sc| (items[sc.idx].item.title.clone(), sc.score))
        .collect();
    out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// A keyword hit must outrank a fuzzy title hit — this is what makes the
/// imported trigger words (`stea`, `myip`) behave like AltRun's.
#[test]
fn exact_keyword_beats_fuzzy_title() {
    let steam = Item {
        id: "a".into(),
        title: "Steam 客户端".into(),
        keywords: vec!["stea".into()],
        actions: vec![Action::run("steam.exe")],
        ..Default::default()
    };
    // A title that fuzzy-matches "stea" just as well, but has no keyword.
    let other = Item {
        id: "b".into(),
        title: "steamcmd 工具".into(),
        actions: vec![Action::run("steamcmd.exe")],
        ..Default::default()
    };
    let idx = vec![index_for(steam), index_for(other)];
    let ranked = score(&idx, "stea");
    assert_eq!(
        ranked[0].0, "Steam 客户端",
        "keyword match must win: {ranked:?}"
    );
    assert!(ranked[0].1 > 1000.0, "bonus applied: {ranked:?}");
}

/// A keyword that is not in the title at all must still be reachable —
/// this is the `myip` / `b` case from the imported AltRun list.
#[test]
fn keyword_only_match_is_reachable() {
    let item = Item {
        id: "c".into(),
        title: "我的IP地址".into(),
        keywords: vec!["myip".into()],
        actions: vec![Action::run("nslookup")],
        ..Default::default()
    };
    let ranked = score(&[index_for(item)], "myip");
    assert_eq!(ranked.len(), 1, "trigger word must be searchable");
}

/// Prefix/contains tiers keep their order: exact > prefix > contains.
#[test]
fn keyword_tiers_rank_in_order() {
    let mk = |id: &str, title: &str, kw: &str| {
        index_for(Item {
            id: id.into(),
            title: title.into(),
            keywords: vec![kw.into()],
            actions: vec![Action::run("x.exe")],
            ..Default::default()
        })
    };
    let idx = vec![
        mk("1", "包含的", "xxabxx"),
        mk("2", "前缀的", "abxx"),
        mk("3", "精确的", "ab"),
    ];
    let ranked = score(&idx, "ab");
    let titles: Vec<&str> = ranked.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(titles, vec!["精确的", "前缀的", "包含的"], "got {ranked:?}");
}

/// The demo items must be findable by the keyword a user would type.
#[test]
fn seed_items_are_searchable_by_keyword() {
    let idx: Vec<Indexed> = seed_items().into_iter().map(index_for).collect();
    for (query, expected) in [("calc", "计算器"), ("notepad", "记事本"), ("bing", "Bing")] {
        let ranked = score(&idx, query);
        assert_eq!(ranked[0].0, expected, "query {query} -> {ranked:?}");
    }
}

/// The icon path has to cope with every shape a command target takes.
#[test]
fn icon_source_handles_command_shapes() {
    // Bare name resolved through PATH (how the bundled demo commands look).
    assert!(icon_source("cmd.exe").is_some(), "bare name via PATH");
    // Absolute path with arguments, quoted.
    let quoted = icon_source(r#""C:\Windows\System32\notepad.exe" -foo"#);
    assert!(quoted.is_some(), "quoted path with arguments");
    assert!(quoted.unwrap().ends_with("notepad.exe"));
    // A directory.
    assert!(icon_source(r"C:\Windows").is_some(), "directory");
    // URLs and junk have no icon behind them.
    assert!(icon_source("https://github.com").is_none(), "url");
    assert!(icon_source("").is_none(), "empty");
    assert!(icon_source(r"C:\definitely\missing\nope.exe").is_none());
    // Bare names without an extension still resolve (PATHEXT), and so do
    // environment variables once expanded — both shapes come straight out
    // of the AltRun list (`nslookup`, `%WINDIR%`).
    assert!(icon_source("nslookup").is_some(), "bare name, no extension");
    assert!(icon_source("mspaint").is_some(), "bare name, no extension");
    assert!(
        icon_source("cmd /k {p}").is_some(),
        "command line whose head is a bare name"
    );
    assert!(
        icon_source(r"shutdown /s /t 5").is_some(),
        "system tool with arguments"
    );
    let windir = exec::expand_env("%WINDIR%");
    assert!(icon_source(&windir).is_some(), "expanded %WINDIR%");
}

// ---- parameter prompt (P1-1) ------------------------------------------

fn history(entries: &[(&str, u32)]) -> Vec<(String, u32)> {
    entries.iter().map(|(v, n)| (v.to_string(), *n)).collect()
}

fn prompt_with(entries: &[(&str, u32)], run_line: bool) -> Prompt {
    let item = Item {
        id: "p".into(),
        title: "百度搜索".into(),
        keywords: vec!["b".into()],
        actions: vec![Action::open("http://www.baidu.com/s?wd=")],
        ..Default::default()
    };
    let mut action = item.default_action().cloned().unwrap();
    if run_line {
        action.effect = Effect::Builtin {
            verb: BuiltinVerb::RunInput,
        };
    }
    Prompt::new(item, action, history(entries))
}

#[test]
fn history_filter_is_case_insensitive_and_keeps_order() {
    let h = history(&[("Rust 教程", 3), ("egui notes", 2), ("rust weekly", 1)]);
    assert_eq!(
        filter_history(&h, ""),
        vec![0, 1, 2],
        "empty query: all of it"
    );
    assert_eq!(filter_history(&h, "  "), vec![0, 1, 2], "blank query too");
    assert_eq!(filter_history(&h, "rust"), vec![0, 2], "order = use count");
    assert_eq!(filter_history(&h, "RUST"), vec![0, 2], "case-insensitive");
    assert_eq!(filter_history(&h, "gui"), vec![1], "substring, not prefix");
    assert!(filter_history(&h, "没有这个").is_empty());
}

/// Enter uses the typed text until a suggestion is highlighted.
#[test]
fn prompt_value_prefers_the_highlighted_suggestion() {
    let mut p = prompt_with(&[("rust", 5), ("egui", 1)], false);
    assert_eq!(p.value(), "", "nothing typed yet");

    p.text = "  my own query  ".into();
    p.refilter();
    assert_eq!(p.value(), "my own query", "typed text is trimmed");
    assert_eq!(p.suggestions.len(), 0, "no history matches");

    // Down highlights the first suggestion of the list, and that is what
    // Enter then runs; the typed text is left alone.
    p.text.clear();
    p.refilter();
    p.move_cursor(1);
    assert_eq!(p.cursor, Some(0));
    assert_eq!(p.value(), "rust");
    p.move_cursor(1);
    assert_eq!(p.value(), "egui");
    // Clamped, not wrapped: holding Down must not jump back to the top.
    p.move_cursor(1);
    assert_eq!(p.value(), "egui");

    // Typing again drops the highlight.
    p.text = "ru".into();
    p.refilter();
    assert_eq!(p.cursor, None);
    assert_eq!(p.suggestions, vec![0]);
    assert_eq!(p.value(), "ru");
}

#[test]
fn prompt_cursor_stays_none_without_history() {
    let mut p = prompt_with(&[], false);
    p.move_cursor(1);
    assert_eq!(p.cursor, None);
    assert_eq!(p.value(), "");
    assert!(p.history.is_empty());
    assert_eq!(p.empty_hint(), "请输入参数（Esc 返回）");
}

/// `运行` takes the text as the command line itself, and says so.
#[test]
fn run_input_prompt_is_recognised() {
    let p = prompt_with(&[], true);
    assert!(p.run_line);
    assert_eq!(p.empty_hint(), "输入要运行的命令（Esc 返回）");
    let q = prompt_with(&[], false);
    assert!(!q.run_line, "a search template is not a command line");
}

// ---- add / edit card --------------------------------------------------

/// A dropped path arrives with all three fields filled in.
#[test]
fn add_card_prefills_from_the_path() {
    let form = AddForm::from_path(r"C:\Tools\My App.exe", vec![]);
    assert_eq!(form.keyword, "My App");
    assert_eq!(form.title, "My App");
    assert_eq!(form.command, r"C:\Tools\My App.exe");
    assert_eq!(form.origin, AddOrigin::External);
    assert!(!form.is_editing());
    assert_eq!(form.confirm_label(), "添加");
}

/// F2 fills the same card from the item, and remembers what it is editing.
#[test]
fn add_card_edits_an_existing_item() {
    let item = Item {
        id: "x".into(),
        title: "GitHub".into(),
        // Imported rows can carry several trigger words; only the first is
        // on the card, the rest must survive (the confirm path keeps them).
        keywords: vec!["gh".into(), "github".into()],
        actions: vec![Action::run(r"C:\Tools\gh.exe --fast")],
        source: store::Source {
            provider: "manual".into(),
            external_id: "c:\\tools\\gh.exe".into(),
        },
        ..Default::default()
    };
    let form = AddForm::from_item(item.clone()).expect("a command line is editable");
    assert_eq!(form.keyword, "gh");
    assert_eq!(form.title, "GitHub");
    assert_eq!(form.command, r"C:\Tools\gh.exe --fast");
    assert_eq!(form.origin, AddOrigin::Launcher);
    assert!(form.is_editing());
    assert_eq!(form.confirm_label(), "保存");
    assert_eq!(form.editing.as_ref().map(|i| i.keywords.len()), Some(2));
}

/// Items whose effect is not a command line cannot be edited here — better
/// to say so than to show an empty box that would overwrite the verb.
#[test]
fn add_card_refuses_builtin_effects() {
    let item = Item {
        id: "x".into(),
        title: "显示桌面".into(),
        actions: vec![Action {
            label: "默认".into(),
            effect: Effect::Builtin {
                verb: BuiltinVerb::MinimizeAll,
            },
        }],
        ..Default::default()
    };
    assert!(AddForm::from_item(item).is_none());
}

/// The "no match → add it" entry seeds the card with what was typed.
#[test]
fn blank_card_seeds_the_query() {
    let form = AddForm::blank("my thing");
    assert_eq!(form.keyword, "my thing");
    assert_eq!(form.title, "my thing");
    assert!(form.command.is_empty(), "the user supplies the command");
    assert_eq!(form.origin, AddOrigin::Launcher);
    assert!(form.source_path.is_empty(), "no source path to show");
}

// ---- keyboard flow (P1: AltRun's key table) ---------------------------

/// The rule that keeps digit-named items reachable: bare digits are search
/// text, never a command…
#[test]
fn bare_digits_stay_search_text() {
    for key in [Key::Num1, Key::Num7, Key::Num0] {
        assert_eq!(
            digit_row(key, false, false),
            None,
            "{key:?} must be typeable"
        );
    }
    // …and with a modifier they pick a row, 1-based on screen, 0-based here.
    assert_eq!(digit_row(Key::Num1, true, false), Some(0));
    assert_eq!(digit_row(Key::Num1, false, true), Some(0), "Alt works too");
    assert_eq!(digit_row(Key::Num9, true, false), Some(8));
    // The tenth row is `0`, exactly as AltRun's index column printed it.
    assert_eq!(digit_row(Key::Num0, true, false), Some(9));
    // Anything that is not a digit is not our business.
    assert_eq!(digit_row(Key::A, true, false), None);
    assert_eq!(digit_row(Key::F2, true, false), None);
}

/// …except with an empty box, where a bare digit runs the row it names.
#[test]
fn bare_digits_run_a_row_only_on_an_empty_box() {
    assert_eq!(
        bare_digit_row(Key::Num3, true),
        Some(2),
        "empty box: run row 3"
    );
    assert_eq!(bare_digit_row(Key::Num1, true), Some(0));
    assert_eq!(bare_digit_row(Key::Num0, true), Some(9));
    // The moment there is text in the box, digits belong to the query.
    for key in [Key::Num1, Key::Num3, Key::Num0] {
        assert_eq!(bare_digit_row(key, false), None, "{key:?} must be typeable");
    }
    assert_eq!(bare_digit_row(Key::A, true), None);
    assert_eq!(bare_digit_row(Key::Enter, true), None);
}

// ---- AltRun's trailing-digit rule, adapted to a fuzzy matcher ---------

/// The happy paths: the digit did not help the search, so it is a command.
#[test]
fn trailing_digit_runs_a_row_of_the_previous_list() {
    // `steam` showed 5 rows and `steam3` matches nothing (AltRun's case).
    assert_eq!(
        digit_verdict("steam3", "steam", 5, 0, false),
        DigitVerdict::Run(2)
    );
    // Or the digit changed nothing at all — what a fuzzy matcher needs,
    // because it rarely returns zero (`pycharm6` still matches `pycharm64`).
    assert_eq!(
        digit_verdict("pycharm6", "pycharm", 8, 8, true),
        DigitVerdict::Run(5)
    );
    // `0` is the tenth row, as AltRun's index column printed it.
    assert_eq!(
        digit_verdict("steam0", "steam", 10, 0, false),
        DigitVerdict::Run(9)
    );
}

/// …and every guard that keeps the rule from eating a number the user is
/// typing.
#[test]
fn digit_rules_keep_their_guardrails() {
    // The digit is filtering for real (`b` 8 rows → `b3` 2 rows).
    assert_eq!(
        digit_verdict("b3", "b", 8, 2, false),
        DigitVerdict::DigitFilters
    );
    // A name with digits in it: the prefix already carries one, so the user
    // is typing `pycharm64`, not picking row 4.
    assert_eq!(
        digit_verdict("pycharm64", "pycharm6", 1, 1, true),
        DigitVerdict::PrefixHasDigit
    );
    // AltRun's second guard: the previous list never reached that row.
    assert_eq!(
        digit_verdict("godot4", "godot", 2, 0, false),
        DigitVerdict::NoSuchRow
    );
    // The empty box is its own rule (`consume_bare_digit`).
    assert_eq!(
        digit_verdict("3", "", 8, 8, true),
        DigitVerdict::NoPreviousList
    );
    // The character was not appended to what the previous list was built
    // from (paste, backspace, a click elsewhere).
    assert_eq!(
        digit_verdict("steam3", "stea", 5, 0, false),
        DigitVerdict::NotAnAppend
    );
    // No digit involved.
    assert_eq!(
        digit_verdict("steam", "stea", 8, 5, false),
        DigitVerdict::NotADigit
    );
    // The previous query matched nothing, so there is no list to point at.
    assert_eq!(
        digit_verdict("zz3", "zz", 0, 0, false),
        DigitVerdict::NoPreviousList
    );
}

/// `=N` — the calculator, behind its own prefix.
#[test]
fn calculator_prefix() {
    assert!(is_calc_mode("=1+2"));
    assert!(is_calc_mode("  = 1 + 2"), "leading space is forgiven");
    assert!(!is_calc_mode("1+2"), "no prefix, no calculator");
    assert!(
        is_calc_mode("=x"),
        "still the calculator, just a bad expression"
    );
    assert!(!is_calc_mode(""));

    assert_eq!(calc_expression("=1+2"), "1+2");
    assert_eq!(calc_expression("= 1 + 2 "), "1 + 2");
    assert_eq!(calc_expression("="), "");
    assert_eq!(calc_expression("1+2"), "", "not in calc mode");

    // The whole point: expressions that start with a digit work now, which
    // the bare-digit rules made impossible without a prefix.
    assert_eq!(eval_calc("1+2").as_deref(), Some("3"));
    assert_eq!(eval_calc("(1+2)*3").as_deref(), Some("9"));
    assert_eq!(eval_calc("2^10").as_deref(), Some("1024"));
    assert_eq!(eval_calc("7%4").as_deref(), Some("3"));
    assert_eq!(eval_calc(""), None, "an empty expression is not a number");
    assert_eq!(eval_calc("hello"), None);
    assert_eq!(eval_calc("1/0"), None, "division by zero has no answer");
    // Division must not be integer division (`100/8` was `12`).
    assert_eq!(eval_calc("100/8").as_deref(), Some("12.5"));
    assert_eq!(eval_calc("10/4").as_deref(), Some("2.5"));
    assert_eq!(eval_calc("8/2").as_deref(), Some("4"), "no trailing .0");
    // Float noise is trimmed, tiny values are not rounded away.
    assert_eq!(eval_calc("0.1+0.2").as_deref(), Some("0.3"));
    assert_eq!(eval_calc("1e-15").as_deref(), Some("0.000000000000001"));
}

/// `#N` — the explicit way, which works no matter what the search does.
#[test]
fn explicit_row_selector() {
    assert_eq!(split_selector("b#3"), ("b", Some(2)));
    assert_eq!(split_selector("#3"), ("", Some(2)), "the whole list");
    assert_eq!(split_selector("#1"), ("", Some(0)));
    assert_eq!(split_selector("#0"), ("", Some(9)), "0 is the tenth row");
    assert_eq!(split_selector("#12"), ("", Some(11)), "two digits are fine");
    // Still typing it: the list stays put, nothing fires.
    assert_eq!(split_selector("b#"), ("b", None));
    assert_eq!(split_selector("b#x"), ("b", None));
    assert_eq!(split_selector("a#2b"), ("a", None), "not a pure number");
    // No selector at all: the search box is just a search box.
    assert_eq!(split_selector("plain"), ("plain", None));
    assert_eq!(split_selector(""), ("", None));
}

/// `;` and `'` are AltRun's second and third rows.
#[test]
fn punctuation_rows_match_the_original() {
    assert_eq!(SEMICOLON_ROW, 1, "`;` is the 2nd row on screen");
    assert_eq!(QUOTE_ROW, 2, "`'` is the 3rd row on screen");
}

/// `Ctrl+L`: "recently used" means *used*, inside a week.
#[test]
fn recent_list_window() {
    let now = 1_800_000_000u64;
    assert!(is_recent(now, now), "just launched");
    assert!(is_recent(now - RECENT_WINDOW_SECS, now), "at the edge");
    assert!(
        !is_recent(now - RECENT_WINDOW_SECS - 1, now),
        "one second too old"
    );
    assert!(!is_recent(0, now), "never launched is not recent");
    // A clock that jumped backwards (NTP, DST, a manual fix) must not hide
    // what was just used: a "future" timestamp stays recent.
    assert!(is_recent(now + 10_000, now));
}
