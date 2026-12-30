//! The RSS tab: feeds, search and followed shows.

use crate::*;

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    wire_feeds(window, shared);
    wire_search(window, shared);
    wire_follow(window, shared);
}

/// The feed list, its items and the feed form.
fn wire_feeds(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        window.on_new_feed(move || {
            let Some(w) = weak.upgrade() else { return };
            reset_feed_form(&w);
            w.set_feed_form_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_edit_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let feeds = match store.load_feeds() {
                Ok(f) => f,
                Err(e) => {
                    report_error(&w, "feeds unreadable", e);
                    return;
                }
            };
            let id_str: &str = id.as_ref();
            let Some(feed) = feeds.into_iter().find(|f| f.id == id_str) else {
                w.set_status("feed not found".into());
                return;
            };
            reset_feed_form(&w);
            w.set_feed_form_mode("edit".into());
            w.set_feed_form_id(feed.id.into());
            w.set_feed_url(feed.url.into());
            w.set_feed_name(feed.name.into());
            w.set_follow_quality(feed.follow_quality.into());
            w.set_follow_folder(feed.rule_dir.into());
            w.set_follow_own_folder(feed.show_folders);
            w.set_feed_form_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_feed(move |id, url, name| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let saved = if id.is_empty() {
                commands::add_feed_subscription(&store, url.as_ref(), name.as_ref()).map(Some)
            } else {
                commands::set_feed_url(&store, id.as_ref(), url.as_ref())
                    .and_then(|()| commands::rename_feed(&store, id.as_ref(), name.as_ref()))
                    .map(|()| None)
            };
            let saved = saved.and_then(|new_id| {
                let target = new_id.clone().unwrap_or_else(|| id.to_string());
                commands::set_feed_follow_options(
                    &store,
                    &target,
                    w.get_follow_quality().as_ref(),
                    w.get_follow_folder().as_ref(),
                    w.get_follow_own_folder(),
                )?;
                Ok(new_id)
            });
            match saved {
                Ok(new_id) => {
                    let is_new = new_id.is_some();
                    if let Some(new_id) = new_id {
                        w.set_selected_feed_id(new_id.into());
                        w.set_selected_feed_entry("".into());
                    }
                    reset_feed_form(&w);
                    w.set_feed_form_open(false);
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                    if is_new {
                        drop(engine);
                        drop(store);
                        let id = lock_refresh(&shared).ask();
                        let sent = lock_requests(&shared)
                            .as_ref()
                            .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(Some(id))).is_ok());
                        if sent {
                            w.set_status(commands::REFRESHING_FEEDS.into());
                        } else {
                            w.set_status("feed refresh failed: worker unavailable".into());
                        }
                    }
                }
                Err(e) => {
                    w.set_feed_form_error(e.message.clone().into());
                    report_cmd_error(&w, "command failed", &e);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_remove_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::remove_feed(&store, id.as_ref()) {
                Ok(_) => {
                    if w.get_selected_feed_id() == id {
                        w.set_selected_feed_id("".into());
                        w.set_selected_feed_entry("".into());
                    }
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if w.get_selected_feed_id() != id {
                w.set_selected_feed_entry("".into());
            }
            w.set_selected_feed_id(id);
            let store = lock_store(&shared);
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_relayout_detail(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_feed_detail_has_item() {
                let title = w.get_feed_detail_title().to_string();
                set_detail_chips(&w, &title);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_feed_entry(move |key| {
            let Some(w) = weak.upgrade() else { return };
            w.set_selected_feed_entry(key.clone());
            // Selecting an item marks it read, clearing its unread dot.
            if let Some((feed_id, entry_key)) = split_feed_row_key(key.as_ref()) {
                let store = lock_store(&shared);
                if let Err(e) = store.mark_items_read(feed_id, &[entry_key.to_owned()]) {
                    report_error(&w, "mark read failed", e);
                    return;
                }
                if let Err(e) = update_feed_panel(&w, &store) {
                    report_error(&w, "feeds unreadable", e);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_mark_items_read(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let selected = w.get_selected_feed_id().to_string();
            let caches = match store.load_all_entry_caches() {
                Ok(c) => c,
                Err(e) => {
                    report_error(&w, "feeds unreadable", e);
                    return;
                }
            };
            for (feed_id, list) in &caches {
                if selected != "all" && selected != "unread" && feed_id != &selected {
                    continue;
                }
                let keys: Vec<String> = list.iter().map(|e| e.key.clone()).collect();
                if let Err(e) = store.mark_items_read(feed_id, &keys) {
                    report_error(&w, "mark read failed", e);
                    return;
                }
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_filter_feed_entries(move |query| {
            let Some(w) = weak.upgrade() else { return };
            w.set_feed_item_query(query);
            let store = lock_store(&shared);
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_refresh_feeds(move || {
            let Some(w) = weak.upgrade() else { return };
            let id = lock_refresh(&shared).ask();
            let sent = lock_requests(&shared)
                .as_ref()
                .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(Some(id))).is_ok());
            if sent {
                w.set_status(commands::REFRESHING_FEEDS.into());
            } else {
                w.set_status("feed refresh failed: worker unavailable".into());
            }
        });
    }
}

/// Search over the cached feed items.
fn wire_search(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_search(move |query| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            set_search_tag_options(&w, &store);
            run_search(&w, &store, query.as_ref());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_search_toggle_facet(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let rows: Vec<FacetRow> = w
                .get_search_facets()
                .iter()
                .map(|mut r| {
                    if r.index == index {
                        r.checked = !r.checked;
                    }
                    r
                })
                .collect();
            w.set_search_facets(ModelRc::new(Rc::new(VecModel::from(rows))));
            let store = lock_store(&shared);
            run_search(&w, &store, w.get_search_query().as_ref());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_search_tag(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            w.set_search_tag(tag);
            w.set_chip_open("".into());
            let store = lock_store(&shared);
            run_search(&w, &store, w.get_search_query().as_ref());
        });
    }

    {
        let weak = window.as_weak();
        window.on_toggle_result(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let groups = w.get_result_groups();
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            if let Some(mut group) = groups.row_data(index) {
                group.open = !group.open;
                groups.set_row_data(index, group);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_download_hit(move |link, feed_id, title| {
            let Some(w) = weak.upgrade() else { return };
            let link = link.to_string();
            // A feed download presets the matching rule's layout override;
            // search hits (empty feed id) use the global default.
            let layout = {
                let store = lock_store(&shared);
                let fallback = commands::default_layout(&store);
                if feed_id.as_str().is_empty() {
                    fallback
                } else {
                    store
                        .load_rules()
                        .unwrap_or_default()
                        .iter()
                        .find(|r| {
                            r.enabled
                                && r.applies_to(feed_id.as_str())
                                && pixeltorrent::rules::title_matches_rule(r, title.as_str())
                        })
                        .map(|r| r.layout.resolve(fallback))
                        .unwrap_or(fallback)
                }
            };
            if commands::is_magnet(&link) {
                offer_add(&shared, PendingSource::Magnet(link), Some(layout));
                return;
            }
            if !(link.starts_with("http://") || link.starts_with("https://")) {
                w.set_status("search hit is not a magnet or http(s) link".into());
                return;
            }
            // Download off the UI thread: the worker fetches the bytes and
            // opens the add window; nothing is written to a temp file.
            w.set_status(commands::FETCHING_TORRENT.into());
            let sent = lock_requests(&shared).as_ref().is_some_and(|tx| {
                tx.send(WorkerRequest::FetchHit {
                    link,
                    layout: Some(layout),
                })
                .is_ok()
            });
            if !sent {
                w.set_status("hit download failed: worker unavailable".into());
            }
        });
    }
}

/// Followed shows and the Follow dialog.
fn wire_follow(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_refresh_shows(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            refresh_shows(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_show(move |feed_id, show, release| {
            let Some(w) = weak.upgrade() else { return };
            calendar_ui::clear_follow_context(&shared);
            open_follow_dialog(&w, &shared, feed_id, show, release, Default::default());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_preview_changed(move |start, from| {
            let Some(w) = weak.upgrade() else { return };
            w.set_follow_start(start);
            w.set_follow_from_episode(from);
            let store = lock_store(&shared);
            refresh_follow_preview(&w, &shared, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_confirm(move |start, from| {
            let Some(w) = weak.upgrade() else { return };
            let feed_id = w.get_follow_feed_id().to_string();
            let show = w.get_follow_title().to_string();
            let release = w.get_follow_release().to_string();
            let codec = w.get_follow_codec().to_string();
            let seasons = w.get_follow_seasons().to_string();
            let seasons = (seasons.as_str(), w.get_follow_unnumbered());
            let per_day = w.get_follow_per_day();
            let opts =
                match follow_options(start.as_ref(), from.as_ref(), &codec, seasons, &per_day) {
                    Ok(o) => o,
                    Err(e) => {
                        w.set_follow_preview_error(e.into());
                        return;
                    }
                };
            let calendar = calendar_ui::follow_context(&shared);
            let store = lock_store(&shared);
            match commands::confirm_follow_with(
                &store,
                &feed_id,
                &show,
                &release,
                &opts,
                rss::now_unix(),
                &calendar
                    .as_ref()
                    .map(|p| p.extra.clone())
                    .unwrap_or_default(),
            ) {
                Ok((series_id, preview)) => {
                    if let Some(plan) = calendar.filter(|p| p.anilist_id != 0) {
                        if let Some(show) = &plan.new_show {
                            if let Err(e) = pixeltorrent::calendar::add_show(&store, show) {
                                report_cmd_error(&w, "calendar", &e);
                            }
                        }
                        if let Err(e) = pixeltorrent::calendar::link_followed(
                            &store,
                            plan.anilist_id,
                            &series_id,
                        ) {
                            report_cmd_error(&w, "calendar", &e);
                        }
                    }
                    calendar_ui::clear_follow_context(&shared);
                    w.global::<Cal>().invoke_refresh();
                    w.set_follow_open(false);
                    w.set_follow_preview_error("".into());
                    w.set_status(format!("Following {show}. {}", preview.summary()).into());
                    // Poll now so the approved releases enter the queue.
                    let _ = lock_requests(&shared)
                        .as_ref()
                        .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(None)).is_ok());
                }
                Err(e) => {
                    w.set_follow_preview_error(e.message.into());
                    return;
                }
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
            let _ = refresh_dl_rules(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            calendar_ui::clear_follow_context(&shared);
            w.set_follow_open(false);
            w.set_follow_preview_summary("".into());
            w.set_follow_preview_error("".into());
            w.set_follow_preview_rows(ModelRc::new(Rc::new(VecModel::from(
                Vec::<FollowRow>::new(),
            ))));
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_unfollow_show(move |series_id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match following::unfollow(&store, series_id.as_ref()) {
                Ok(()) => w.set_status("".into()),
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
            let _ = refresh_dl_rules(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_remove_followed(move |series_id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match commands::remove_series(&store, series_id.as_ref()) {
                Ok(_) => w.set_status("".into()),
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
            let _ = refresh_dl_rules(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_pick_show(move |item, show| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match following::pick_show(&store, item.as_ref(), show.as_ref()) {
                Ok(()) => w.set_status("".into()),
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
            refresh_shows(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_show_tags(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let id = following::show_tag_id(key.as_ref());
            refresh_tag_menu(&w, &shared, &id);
            w.set_show_tags_id(id.into());
        });
    }

    {
        let weak = window.as_weak();
        window.on_browse_follow_folder(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_follow_folder(dir.to_string_lossy().into_owned().into());
            }
        });
    }
}
