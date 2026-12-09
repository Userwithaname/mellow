use adw::{prelude::*, subclass::prelude::*};
use core::cell::{Cell, OnceCell, RefCell};
use core::mem;
use core::time::Duration;
use gtk::CompositeTemplate;
use gtk::{gdk, gio, glib, graphene};

use crate::excuses::EXP_INIT;
use crate::library::{Library, library_tx};
use crate::player::{PlayerRequest, QueueItem};
use crate::ui::gtk_ext::GtkPictureExt;
use crate::ui::queue_page::QueueScrollAction;
use crate::ui::{ListRow, QueueItemObject, QueueSubpage, UpdateUI};
use crate::util::{Forever, wrap_index};

const NUM_ITEMS_AHEAD: usize = 45;
const NUM_ITEMS_BEHIND: usize = 45;
const ROW_HEIGHT: usize = 55;
const PAN_UP_BUTTON_HEIGHT: i32 = 44;
const PAN_REPEAT_DELAY: Duration = Duration::from_millis(165);
const PAN_REPEAT_DELAY_MIN: Duration = Duration::from_millis(5);
const PAN_REPEAT_SPEEDUP: Duration = Duration::from_millis(2);

#[derive(Default, CompositeTemplate)]
#[template(file = "queue_page.ui")]
pub struct QueuePage {
    #[template_child]
    header_normal: TemplateChild<adw::HeaderBar>,
    #[template_child]
    pub shuffle_toggle: TemplateChild<gtk::ToggleButton>,
    pub shuffle_signal_handler: OnceCell<glib::SignalHandlerId>,
    #[template_child]
    pub repeat_toggle: TemplateChild<gtk::ToggleButton>,
    pub repeat_signal_handler: OnceCell<glib::SignalHandlerId>,

    #[template_child]
    header_selection: TemplateChild<adw::HeaderBar>,
    #[template_child]
    pub remove_selection: TemplateChild<gtk::Button>,

    pub selections: Forever<RefCell<Vec<(u32, QueueItem)>>>,

    #[template_child]
    list_box: TemplateChild<gtk::ListBox>,
    #[template_child]
    drag_widget: TemplateChild<gtk::Fixed>,
    #[template_child]
    scrolled_window: TemplateChild<gtk::ScrolledWindow>,

    #[template_child]
    view_stack: TemplateChild<adw::ViewStack>,
    #[template_child]
    pan_up_button: TemplateChild<gtk::Button>,
    #[template_child]
    pan_down_button: TemplateChild<gtk::Button>,
    #[template_child]
    pub to_playing: TemplateChild<gtk::Button>,

    pub subpage: OnceCell<QueueSubpage>,

    view_pan_offset: Cell<isize>,
    queue_item_objects: RefCell<Vec<QueueItemObject>>,
    list_model: OnceCell<gio::ListStore>,
    pub drag_row: OnceCell<ListRow>,
    pub next_scroll_pos: Cell<QueueScrollAction>,
    pan_loop_direction: Cell<PanLoopDirection>,

    pub song_queue: RefCell<Box<[QueueItem]>>,
    pub playing_index: Cell<usize>,
    pub queue_length: Cell<usize>,
    last_repeat_mode: Cell<bool>,
}

#[derive(Default, Copy, Clone)]
enum PanLoopDirection {
    Up,
    #[default]
    None,
    Down,
}

#[gtk::template_callbacks]
impl QueuePage {
    #[template_callback]
    pub fn handle_open_library(&self) {
        UpdateUI::FocusLibrary.send();
    }
    #[template_callback]
    pub fn handle_exit_selection(&self) {
        self.set_selection_mode(vec![]);
    }
    #[template_callback]
    pub fn handle_remove_selected(&self) {
        let selected_items = mem::take(&mut *self.selections.borrow_mut());
        if !selected_items.is_empty() {
            UpdateUI::Notification(
                format!("Removed {} items from the queue", selected_items.len()),
                Some(Box::new(("Undo", Box::new(|| PlayerRequest::Undo.send())))),
            )
            .send();
            PlayerRequest::RemoveItems(selected_items.iter().map(|item| item.0 as usize).collect())
                .send();
        }

        self.set_selection_mode(vec![]);
    }
    #[template_callback]
    pub fn handle_pan_up(&self) {
        self.next_scroll_pos.set(QueueScrollAction::Retain);
        self.view_pan_offset
            .set((self.view_pan_offset.get() - 1) % self.queue_length.get() as isize);
        self.draw_queue(self.playing_index.get());
    }
    #[template_callback]
    pub fn handle_pan_down(&self) {
        self.next_scroll_pos.set(QueueScrollAction::Offset(1));
        self.view_pan_offset
            .set((self.view_pan_offset.get() + 1) % self.queue_length.get() as isize);
        self.draw_queue(self.playing_index.get());
    }
    #[template_callback]
    pub fn handle_show_playing(&self) {
        if let Ok(model_index) = self.queue_index_to_model(self.playing_index.get())
            && self.view_pan_offset.get() == 0
        {
            self.scroll_to_model_item(model_index);
        } else {
            self.next_scroll_pos.set(QueueScrollAction::ToPlaying);
            self.draw_queue(self.playing_index.get());
        }
    }

    #[inline]
    fn start_pan_loop(&self, direction: PanLoopDirection) {
        self.pan_loop_direction.set(direction);
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to=queue_page)]
            self,
            async move {
                let mut repeat_delay = PAN_REPEAT_DELAY;
                loop {
                    match queue_page.pan_loop_direction.get() {
                        PanLoopDirection::Down => queue_page.handle_pan_down(),
                        PanLoopDirection::None => return,
                        PanLoopDirection::Up => queue_page.handle_pan_up(),
                    }
                    glib::timeout_future(repeat_delay).await;
                    repeat_delay = (repeat_delay - PAN_REPEAT_SPEEDUP).max(PAN_REPEAT_DELAY_MIN);
                }
            }
        ));
    }
    #[inline]
    fn stop_pan_loop(&self) {
        self.pan_loop_direction.set(PanLoopDirection::None);
    }

    #[inline]
    pub fn scroll_to_pos(&self, scroll_target: f64) {
        let scrolled_window = self.scrolled_window.get();
        // WORKAROUND: Setting the scroll position in an idle task because it
        // doesn't update otherwise
        glib::idle_add_local_once(move || scrolled_window.vadjustment().set_value(scroll_target));
    }

    #[inline]
    pub fn scroll_to_item(&self, index: usize) {
        if let Ok(model_index) = self.queue_index_to_model(index) {
            self.scroll_to_model_item(model_index);

            #[cfg(feature = "verbose-warnings")]
            self.model_index_to_queue_discrepancy_check(model_index, index);
        }
    }
    #[inline]
    pub fn scroll_to_model_item(&self, model_index: usize) {
        self.scroll_to_pos(
            (model_index * ROW_HEIGHT) as f64
                + (self.pan_up_button.is_visible() as i32 * PAN_UP_BUTTON_HEIGHT) as f64,
        );
    }

    #[inline]
    pub fn set_queue_items(&self, queue: Box<[QueueItem]>) {
        self.song_queue.replace(queue);
    }

    pub fn draw_queue(&self, playing: usize) {
        let queue = &**self.song_queue.borrow();
        self.playing_index.set(playing);
        let queue_length = queue.len();
        let old_queue_length = self.queue_length.replace(queue_length);

        if queue_length == 0 {
            self.view_stack.set_visible_child_name("queue_empty");
            self.list_model.get().unwrap().remove_all();
            self.queue_item_objects.take();
            self.next_scroll_pos.take();
            return;
        }
        self.view_stack.set_visible_child_name("song_queue");

        // Validate queue selection positions if items were added or removed
        if queue_length != old_queue_length
            && let selections = &mut *self.selections.borrow_mut()
            && !selections.is_empty()
        {
            let selections = (mem::take(selections).into_iter()).filter_map(|mut selection| {
                let index = selection.0 as usize;
                if selection.1 == queue[index] {
                    return Some(selection);
                }

                // IDEA: It might be more efficient to check the item at the previous offset
                // first (by offsetting `index` directly on each iteration) and then using this
                // offset on top, but this logic only applies when looping in reverse since
                // `selection` indexes are sorted high-to-low. If one item is offset, it is likely
                // that other items ahead will be offset by the same amount.
                let mut offset = 0;
                let (mut left, mut right) = (queue[..index].iter(), queue[index + 1..].iter());
                loop {
                    offset += 1;
                    match (left.next_back(), right.next()) {
                        (Some(left), _) if *left == selection.1 => break selection.0 -= offset,
                        (_, Some(right)) if *right == selection.1 => break selection.0 += offset,
                        // NOTE: If the selected item is no longer present, this will loop through
                        // the entire queue before determining it doesn't exist. Should the number
                        // of iterations be limited somehow?
                        (None, None) => return None,
                        _ => (),
                    }
                }
                Some(selection)
            });
            self.set_selection_mode(selections.collect());
        }

        // Panning offset has to be updated first to avoid having to draw twice
        if let QueueScrollAction::ToPlaying = self.next_scroll_pos.get() {
            self.view_pan_offset.set(0);
        }

        let center = wrap_index(playing as isize + self.view_pan_offset.get(), queue_length);
        let start = center.saturating_sub(NUM_ITEMS_BEHIND);
        let end = (center + NUM_ITEMS_AHEAD).min(queue.len());

        let mut items: Vec<QueueItemObject> = Self::items_to_objects(
            queue.iter().skip(start).take(end - start).enumerate(),
            playing,
            start,
        )
        .collect();

        let repeat_mode = self.repeat_toggle.is_active();
        let last_repeat_mode = self.last_repeat_mode.replace(repeat_mode);

        if repeat_mode {
            // FIX: Incorrect offset when toggling repeat mode on a short queue
            let n_items_before = (NUM_ITEMS_BEHIND - (center - start)).min(queue_length - 1);
            if n_items_before > 0 {
                if repeat_mode != last_repeat_mode {
                    self.next_scroll_pos.set(QueueScrollAction::Offset(
                        n_items_before as i32, //
                    ));
                }
                let start = (queue.len() - n_items_before).max(center + 1);
                items.splice(
                    0..0,
                    Self::items_to_objects(queue.iter().skip(start).enumerate(), playing, start),
                );
            }
            let n_items_after = NUM_ITEMS_AHEAD - (end - center);
            if n_items_after > 0 {
                let end = n_items_after.min(center);
                items.extend(Self::items_to_objects(
                    queue.iter().take(end).enumerate(),
                    playing,
                    0,
                ));
            }
        } else if repeat_mode != last_repeat_mode {
            self.next_scroll_pos.set(QueueScrollAction::Offset(
                -(NUM_ITEMS_BEHIND.saturating_sub(center) as i32),
            ));
        }

        let list_model = self.list_model.get().unwrap();
        list_model.splice(0, list_model.n_items(), &items);
        let old_visible_items = mem::replace(&mut *self.queue_item_objects.borrow_mut(), items);

        // Unload unneeded artworks and keep a few surrounding song artworks loaded
        // Items panned off-screen will not keep their detailed artworks loaded
        let old_visible_items: Box<[QueueItem]> = old_visible_items
            .iter()
            .map(|object| QueueItem::clone(object.queue_item()))
            .collect();
        let keep_artworks_range = playing.saturating_sub(1)..(playing + 2).min(queue_length);
        let keep_artworks = queue.get(keep_artworks_range).unwrap_or_default().to_vec();
        Library::run_task(library_tx(), move || {
            for item in old_visible_items {
                if !keep_artworks.contains(&item) {
                    item.map_song(|song| song.unload_detailed());
                }
            }
            for keep in keep_artworks {
                keep.map_song(|song| song.load_detailed());
            }
        });

        let last_up_button_visible = self.pan_up_button.is_visible();
        let up_button_visible = repeat_mode || center > NUM_ITEMS_BEHIND;
        self.pan_up_button.set_visible(up_button_visible);
        self.pan_down_button.set_visible(
            repeat_mode || queue_length.saturating_sub(center) > NUM_ITEMS_AHEAD, //
        );

        match self.next_scroll_pos.take() {
            // Re-apply the scroll position, because it resets on every change
            QueueScrollAction::Retain => self.scroll_to_pos({
                self.scrolled_window.vadjustment().value()
                    - ((last_up_button_visible ^ up_button_visible) as i32
                        * ((1 - up_button_visible as i32 * 2) * PAN_UP_BUTTON_HEIGHT))
                        as f64
            }),
            // Scroll the view by N items (for correcting the scroll position after an action)
            QueueScrollAction::Offset(offset) => self.scroll_to_pos(
                self.scrolled_window.vadjustment().value()
                    + ((last_up_button_visible ^ up_button_visible) as i32
                        * ((up_button_visible as i32 * 2 - 1) * PAN_UP_BUTTON_HEIGHT)
                        + offset * ROW_HEIGHT as i32) as f64,
            ),
            // Scroll to the currently playing item
            QueueScrollAction::ToPlaying => self.scroll_to_item(playing),
        }
    }

    pub fn recenter_queue(&self, new_playing: isize) {
        let playing = self.playing_index.get() as isize;
        let scroll_offset = ((playing - new_playing) + self.view_pan_offset.replace(0)) as i32;
        let num_rows = self.queue_item_objects.borrow().len();
        self.next_scroll_pos.set(
            // WORKAROUND: Check if the scroll offset is correct or fallback to `ToPlaying` so
            // the item stays in view if `new_index` crosses the repeat mode wrapping point
            // (the condition assumes `NUM_ITEMS_BEHIND` and `NUM_ITEMS_AHEAD` are equal)
            // Note that the condition for short queues extends to some correct casses as well
            if scroll_offset.abs() <= NUM_ITEMS_BEHIND as i32
                && (num_rows <= self.queue_length.get()
                    || scroll_offset.abs() < self.scrolled_window.height() / ROW_HEIGHT as i32)
            {
                QueueScrollAction::Offset(scroll_offset)
            } else {
                QueueScrollAction::ToPlaying
            },
        );
    }

    #[inline]
    fn items_to_objects<I, 'i>(
        items_iter: I,
        playing_index: usize,
        start_index: usize,
    ) -> impl Iterator<Item = QueueItemObject>
    where
        I: Iterator<Item = (usize, &'i QueueItem)>,
    {
        items_iter.map(move |(index, item)| {
            let q_index = index + start_index;
            QueueItemObject::new(q_index as u32, q_index == playing_index, item.clone())
        })
    }

    /// Takes a queue item index and returns the index to access its object
    ///
    /// # Errors
    /// Returns the index in the `Err` variant if it is outside of the queue
    /// range, or `usize::MAX` (`!0`) if the resulting index is nonsensical.
    /// An `Err` value of `!0` usually means that the item would appear before
    /// the first item shown.
    ///
    /// # Panics
    /// Panics if `self.queue_item_objects` `RefCell` is mutably borrowed
    #[inline]
    fn queue_index_to_model(&self, queue_index: usize) -> Result<usize, usize> {
        let queue_objects_length = self.queue_item_objects.borrow().len();
        let center = wrap_index(
            self.playing_index.get() as isize + self.view_pan_offset.get(),
            self.queue_length.get(),
        );
        match self.repeat_toggle.is_active() {
            false => {
                let start = center.saturating_sub(NUM_ITEMS_BEHIND);
                if queue_index < start {
                    return Err(usize::MAX);
                }
                match queue_index + NUM_ITEMS_BEHIND.min(center) - center {
                    value if value >= queue_objects_length => Err(value),
                    value => Ok(value),
                }
            }
            true => {
                let queue_length = self.queue_length.get();
                let model_length = self.queue_item_objects.borrow().len();
                if queue_length == 0 {
                    return Err(usize::MAX);
                }

                let start = center.saturating_sub(NUM_ITEMS_BEHIND);
                let n_items_before = NUM_ITEMS_BEHIND
                    .min(queue_length - 1 - start)
                    .saturating_sub(center - start);

                // Wrapping over the start of the queue
                if n_items_before > 0 && queue_index > center + NUM_ITEMS_AHEAD {
                    let from = queue_length - n_items_before;
                    match queue_index.checked_sub(from) {
                        Some(value) if value >= model_length => return Err(value),
                        Some(value) => return Ok(value),
                        None => return Err(usize::MAX),
                    };
                }

                // Non-wrapped items
                if let Some(value) = (queue_index + NUM_ITEMS_BEHIND.min(center))
                    .checked_sub(center)
                    .map(|i| i + n_items_before)
                    && value < model_length
                {
                    return Ok(value);
                }

                // Wrapping over the end of the queue
                let n_items_after = queue_length - center.saturating_sub(NUM_ITEMS_AHEAD);
                match queue_index + n_items_after {
                    value if value >= model_length => Err(value),
                    value => Ok(value),
                }
            }
        }
    }
    /// Takes a model index and returns the index to access its queue item
    #[inline]
    #[must_use]
    fn model_index_to_queue(&self, model_index: usize) -> usize {
        let center_index = wrap_index(
            self.playing_index.get() as isize + self.view_pan_offset.get(),
            self.queue_length.get(),
        );
        match self.repeat_toggle.is_active() {
            false => model_index + center_index - NUM_ITEMS_BEHIND.min(center_index),
            true => {
                let queue_length = self.queue_length.get();
                debug_assert!(
                    queue_length != 0,
                    "`model_index_to_queue` used on an empty queue"
                );

                // Wrapping over the start of the queue
                let n_items_behind = NUM_ITEMS_BEHIND
                    .min(queue_length - 1)
                    .saturating_sub(center_index);
                if n_items_behind > 0 {
                    if model_index < n_items_behind {
                        return queue_length - n_items_behind + model_index;
                    }
                    if model_index == n_items_behind {
                        return 0;
                    }
                }

                // Non-wrapped items
                let offset_index = model_index + center_index
                    - NUM_ITEMS_BEHIND.min(center_index)
                    - n_items_behind;
                if offset_index < queue_length {
                    return offset_index;
                }

                // Wrapping over the end of the queue
                offset_index - queue_length
            }
        }
    }

    #[inline]
    fn for_each_row<F: Fn(&gtk::ListBoxRow, i32)>(&self, f: F) {
        let mut i = 0;
        while let Some(row) = &self.list_box.row_at_index(i) {
            f(row, i);
            i += 1;
        }
    }

    #[inline]
    fn toggle_selected_item(&self, item: (u32, QueueItem), object: &QueueItemObject) {
        // FIX: Crashes with "already borrowed" when selecting same item twice in repeat mode
        let mut selections = self.selections.borrow_mut();
        if selections.is_empty() {
            return;
        }
        object.set_selected(
            match selections.binary_search_by(|existing| item.0.cmp(&existing.0)) {
                Err(insert_at) => {
                    selections.insert(insert_at, item);
                    true
                }
                Ok(remove_at) => {
                    selections.remove(remove_at);
                    if selections.is_empty() {
                        drop(selections);
                        self.set_selection_mode(vec![]);
                    }
                    false
                }
            },
        );
    }
    #[inline]
    pub(super) fn set_selection_mode(&self, selections: Vec<(u32, QueueItem)>) {
        let selection_mode = !selections.is_empty();
        *self.selections.borrow_mut() = selections;

        self.header_selection.set_visible(selection_mode);
        self.header_normal.set_visible(!selection_mode);

        let model = self.list_model.get().expect(EXP_INIT);
        self.for_each_row(|list_row, index| {
            let list_row = list_row.downcast_ref::<ListRow>().unwrap().imp();
            list_row.selection_toggle.set_visible(selection_mode);
            list_row.open_subpage_icon.set_visible(!selection_mode);
            if !selection_mode {
                list_row.set_selected(false);
                (model.item(index as u32).unwrap())
                    .downcast::<QueueItemObject>()
                    .unwrap()
                    .set_selected(false);
            }
        });
    }

    pub fn assign_info(&self, index: usize, item: &QueueItem) {
        if let Ok(model_index) = self.queue_index_to_model(index)
            && let queue_item_objects = self.queue_item_objects.borrow()
            && let Some(queue_item_object) = queue_item_objects.get(model_index)
        {
            queue_item_object.assign_info(item);

            // Assign info for repeat mode wrapped item duplicates as well
            let queue_length = self.queue_length.get();
            let model_length = queue_item_objects.len();
            if queue_length < model_length {
                if let Some(wrapped_back) = model_index.checked_sub(queue_length) {
                    queue_item_objects[wrapped_back].assign_info(item);
                }
                let wrapped_ahead = model_index + queue_length;
                if wrapped_ahead < model_length {
                    queue_item_objects[wrapped_ahead].assign_info(item);
                }
            }
        }
    }

    #[inline]
    pub fn assign_artwork(&self, index: usize, artwork: Option<&gdk::Texture>) {
        if let Ok(model_index) = self.queue_index_to_model(index) {
            let queue_item_objects = self.queue_item_objects.borrow();
            queue_item_objects[model_index].set_property("artwork", artwork);

            #[cfg(feature = "verbose-warnings")]
            self.model_index_to_queue_discrepancy_check(model_index, index);

            // Assign artworks for repeat mode wrapped item duplicates as well
            let queue_length = self.queue_length.get();
            let model_length = queue_item_objects.len();
            if queue_length < model_length {
                if let Some(wrapped_back) = model_index.checked_sub(queue_length) {
                    queue_item_objects[wrapped_back].set_property("artwork", artwork);
                }
                let wrapped_ahead = model_index + queue_length;
                if wrapped_ahead < model_length {
                    queue_item_objects[wrapped_ahead].set_property("artwork", artwork);
                }
            }
        }
    }

    #[inline]
    fn setup_model(&self) {
        let model = gio::ListStore::new::<QueueItemObject>();
        let selections = self.selections.static_ref();
        let queue_page = self.to_owned();

        self.list_box.bind_model(Some(&model), move |object| {
            let queue_item_object = object.downcast_ref::<QueueItemObject>().unwrap();
            let queue_row = ListRow::default();
            let row_imp = queue_row.imp();

            queue_row.add_bindings(&[
                queue_item_object
                    .bind_property("title", &queue_row, "title")
                    .sync_create()
                    .build(),
                queue_item_object
                    .bind_property("subtitle", &queue_row, "subtitle")
                    .sync_create()
                    .build(),
                queue_item_object
                    .bind_property("suffix", &*row_imp.suffix_label, "label")
                    .sync_create()
                    .build(),
                queue_item_object
                    .bind_property("artwork", &*row_imp.prefix_image, "paintable")
                    .sync_create()
                    .build(),
                queue_item_object
                    .bind_property("selected", &*row_imp.selection_toggle, "active")
                    .sync_create()
                    .build(),
            ]);

            match queue_item_object.queue_item() {
                QueueItem::Song(_) => {
                    if queue_item_object.artwork().is_none() {
                        queue_row.prefix_image().set_blank();
                        queue_item_object.load_artwork();
                    }
                    if queue_item_object.playing() {
                        queue_row.add_css_class("heading");
                        queue_row.add_css_class("card");
                    }
                }
                QueueItem::Stopper(_) => {
                    queue_row.add_css_class("heading");
                    queue_row.add_css_class("dimmed");

                    // IDEA: A pause icon could be shown in place of the album cover
                }
            }

            let queue_index = queue_item_object.index();
            let selection_mode = {
                let selections = &*selections.borrow();
                for (index, _) in selections {
                    if *index == queue_index {
                        queue_item_object.set_selected(true);
                    }
                }
                !selections.is_empty()
            };
            row_imp.open_subpage_icon.set_visible(!selection_mode);
            row_imp.selection_toggle.set_visible(selection_mode);
            row_imp.selection_toggle.connect_toggled(glib::clone!(
                #[weak(rename_to = queue_page)]
                queue_page,
                #[weak]
                queue_item_object,
                move |_| queue_page.toggle_selected_item(
                    (
                        queue_item_object.index(),
                        queue_item_object.queue_item().clone(),
                    ),
                    &queue_item_object,
                )
            ));

            let queue_index = queue_index as usize;
            queue_row.connect_activated(glib::clone!(
                #[weak(rename_to = selection_toggle)]
                row_imp.selection_toggle,
                move |_| if selections.borrow().is_empty() {
                    UpdateUI::OpenQueueSubpage(queue_index).send();
                } else {
                    selection_toggle.activate();
                }
            ));

            queue_row.upcast::<gtk::Widget>()
        });

        let _ = self.list_model.set(model);
    }
    /// Returns `true` if interaction at a given `start_pos_x`
    /// should drag the queue row, or `false` if not
    #[inline]
    #[must_use]
    const fn should_drag(start_pos_x: f64) -> bool {
        start_pos_x < 65.0
    }
    #[inline]
    fn setup_drag_and_drop(&self) {
        let drag = gtk::GestureDrag::new();
        let drag_row = ListRow::default();
        drag_row.add_css_class("osd");
        self.drag_widget.put(&drag_row, 0.0, 0.0);
        let drag_container = self.drag_widget.parent().unwrap();

        struct DragState(Cell<bool>);
        impl DragState {
            #[inline]
            const fn new(dragging: bool) -> DragState {
                DragState(Cell::new(dragging))
            }
            const fn get(&self) -> bool {
                self.0.get()
            }
            fn set(&self, dragging: bool) {
                self.0.set(dragging);
                UpdateUI::CanCloseSheet(!dragging).send();
            }
            fn reset_state(
                &self,
                queue_page: &QueuePage,
                drag_container: &gtk::Widget,
                drag_row: &ListRow,
            ) {
                queue_page.stop_pan_loop();
                queue_page.for_each_row(|row, _| row.remove_css_class("highlight-top"));
                drag_container.set_visible(false);
                drag_row.to_default();
                self.set(false);
            }
        }

        // These can be static, since they will be needed for the rest of the program runtime
        let dragging: &'static DragState = Box::leak(Box::new(DragState::new(false)));
        let dragged_item: &'static Cell<Option<QueueItem>> = Box::leak(Box::new(Cell::new(None)));
        let dragged_item_index: &'static Cell<usize> = Box::leak(Box::new(Cell::new(0)));
        let drag_offset: &'static Cell<(f64, f64)> = Box::leak(Box::new(Cell::new((0.0, 0.0))));

        drag.connect_drag_begin(glib::clone!(
            #[weak(rename_to=queue_page)]
            self,
            #[weak]
            drag_row,
            #[weak]
            drag_container,
            move |_, start_x, start_y| if queue_page.selections.borrow().is_empty()
                && Self::should_drag(start_x)
            {
                dragging.set(true);

                #[cold]
                fn set_fallback_offsets(
                    drag_offset: &Cell<(f64, f64)>,
                    pan_up_button: &gtk::Button,
                    list_box: &gtk::ListBox,
                    start_y: f64,
                ) {
                    drag_offset.set((
                        // NOTE: X position is incorrect
                        // Not really an issue since this function will likely never run, but
                        // using this instead of `compute_point` might be more efficient if the
                        // offset can be correctly determined (margins could be pre-computed)
                        0.0,
                        ((list_box.parent().unwrap().margin_top() + list_box.margin_top() + 1)
                            + pan_up_button.is_visible() as i32 * PAN_UP_BUTTON_HEIGHT)
                            as f64
                            - start_y % ROW_HEIGHT as f64,
                    ));
                }

                if let Some(row) = queue_page.list_box.row_at_y(start_y as i32) {
                    let row = row.downcast_ref::<ListRow>().unwrap();
                    let row_index = row.index();
                    dragged_item.set(Some(
                        (queue_page.list_model.get().unwrap().item(row_index as u32))
                            .and_downcast::<QueueItemObject>()
                            .unwrap()
                            .queue_item()
                            .clone(),
                    ));
                    dragged_item_index.set(queue_page.model_index_to_queue(row_index as usize));
                    drag_row.copy_from(row);
                    drag_row.set_width_request(row.width() + 2);
                    drag_row.set_height_request(row.height() + 2);
                    if row.has_css_class("heading") {
                        drag_row.add_css_class("heading");
                    } else {
                        drag_row.remove_css_class("heading");
                    }

                    if let Some(point) = drag_container.compute_point(
                        row,
                        &graphene::Point::new(
                            start_x as f32,
                            (start_y - queue_page.scrolled_window.vadjustment().value()) as f32,
                        ),
                    ) {
                        drag_offset.set((-point.x() as f64 - 1.0, -point.y() as f64 - 1.0));
                    } else {
                        set_fallback_offsets(
                            drag_offset,
                            &queue_page.pan_up_button,
                            &queue_page.list_box,
                            start_y,
                        );
                    }
                } else {
                    set_fallback_offsets(
                        drag_offset,
                        &queue_page.pan_up_button,
                        &queue_page.list_box,
                        start_y,
                    );
                }

                let (drag_offset_x, drag_offset_y) = drag_offset.get();
                queue_page.drag_widget.move_(
                    &drag_row,
                    start_x + drag_offset_x,
                    start_y + drag_offset_y - queue_page.scrolled_window.vadjustment().value(),
                );

                drag_container.set_visible(true);
            }
        ));
        drag.connect_update(glib::clone!(
            #[weak(rename_to=queue_page)]
            self,
            #[weak]
            drag_row,
            move |gesture_drag, _| if dragging.get() {
                let (Some((start_x, start_y)), Some((_, offset_y))) =
                    (gesture_drag.start_point(), gesture_drag.offset())
                else {
                    return;
                };

                let end_y = (start_y + offset_y) as i32;
                if let Some(row) = (queue_page.list_box).row_at_y(end_y) {
                    let source_row_index = (queue_page.list_box)
                        .row_at_y(start_y as i32)
                        .map_or_default(|row| row.index());
                    let target_row_index = row.index();

                    // Focus the row at target position (or a pan button) so it scrolls into view
                    match target_row_index {
                        0 => queue_page.pan_up_button.grab_focus(),
                        i if i == queue_page.queue_item_objects.borrow().len() as i32 - 1 => {
                            queue_page.pan_down_button.grab_focus()
                        }
                        _ => row.grab_focus(),
                    };
                    queue_page.stop_pan_loop();

                    queue_page.for_each_row(|list_row, index| {
                        if target_row_index - 1 == index && target_row_index < source_row_index
                            || target_row_index == index && target_row_index > source_row_index
                        {
                            list_row.add_css_class("highlight-top");
                        } else {
                            list_row.remove_css_class("highlight-top");
                        }
                    });
                } else {
                    let last_item_y = (ROW_HEIGHT * (NUM_ITEMS_AHEAD + NUM_ITEMS_BEHIND)) as i32;
                    if (0..last_item_y).contains(&end_y) {
                        queue_page.stop_pan_loop();
                    }
                    if matches!(queue_page.pan_loop_direction.get(), PanLoopDirection::None) {
                        if end_y > last_item_y {
                            queue_page.start_pan_loop(PanLoopDirection::Down);
                            queue_page.pan_down_button.grab_focus();
                        } else if end_y < 0 {
                            queue_page.start_pan_loop(PanLoopDirection::Up);
                            queue_page.pan_up_button.grab_focus();
                        }
                    }

                    queue_page.for_each_row(|row, _| row.remove_css_class("highlight-top"));
                }

                let (drag_offset_x, drag_offset_y) = drag_offset.get();
                queue_page.drag_widget.move_(
                    &drag_row,
                    start_x + drag_offset_x,
                    start_y + drag_offset_y + offset_y
                        - queue_page.scrolled_window.vadjustment().value(),
                );
            }
        ));
        drag.connect_end(glib::clone!(
            #[weak(rename_to=queue_page)]
            self,
            #[weak]
            drag_row,
            #[weak]
            drag_container,
            move |gesture_drag, _| if dragging.get() {
                dragging.reset_state(&queue_page, &drag_container, &drag_row);

                let list_box = &queue_page.list_box;
                let end_y = match gesture_drag.start_point() {
                    Some((_, start_y)) if let Some((_, offset_y)) = gesture_drag.offset() => {
                        start_y + list_box.margin_top() as f64 + offset_y
                    }
                    _ => return,
                };
                let Some(target) = list_box.row_at_y(end_y as i32).map(|row| row.index()) else {
                    return;
                };

                let repeat = queue_page.repeat_toggle.is_active();
                let mut source_index = dragged_item_index.get();
                let expected_item = dragged_item.take().unwrap();
                let song_queue = queue_page.song_queue.borrow();

                // If the queue item changed while dragging (such as when encountering a stopper),
                // find it by looping backwards. (There is currently no way to add items while
                // dragging, so looping backwards should suffice; 10 items should be enough.)
                if !(source_index.saturating_sub(10)..=source_index).any(|i| {
                    if (song_queue.get(i)).is_some_and(|item| *item == expected_item) {
                        source_index = i;
                        return true;
                    }
                    false
                }) {
                    return;
                }
                let long_queue = song_queue.len() > NUM_ITEMS_BEHIND + NUM_ITEMS_AHEAD;
                let source = queue_page.queue_index_to_model(source_index);
                let shift_by = match source {
                    Ok(source) if long_queue => target as isize - source as isize,
                    _ => {
                        let queue_target = queue_page.model_index_to_queue(target as usize);
                        let shift_by = queue_target as isize - source_index as isize;

                        // WORKAROUND: Offsetting to fix an off-by-one issue when reordering items
                        // past the repeat mode wrapping point (for off-screen items); note that
                        // this only diverts the issue to a less common scenario (explained below)
                        // FIX: Off-by-one when shifting an off-screen item by more than half the
                        // length of the queue for long queues in repeat mode (non-wrapping)
                        shift_by
                            - (repeat && shift_by.unsigned_abs() > song_queue.len() / 2) as isize
                                * shift_by.signum()
                    }
                };
                PlayerRequest::Shift {
                    from: source_index,
                    by: shift_by,
                }
                .send();

                // Offset the queue UI scroll position on the next redraw if the playing
                // item is in view (short queues don't need to be offset, even if wrapped
                // items are shown (in repeat mode))
                let playing_index = queue_page.playing_index.get();
                if long_queue && let Ok(playing) = queue_page.queue_index_to_model(playing_index) {
                    let source = match source {
                        Ok(source) | Err(source) => source,
                    };
                    let target = target as usize;
                    queue_page.next_scroll_pos.set(QueueScrollAction::Offset(
                        match repeat || playing_index > NUM_ITEMS_BEHIND {
                            false if source < playing || source == !0 && target > playing => 1,
                            true if source > playing && target <= playing => -1,
                            true if source < playing && target >= playing => 1,
                            true if source == playing => -shift_by as i32,
                            _ => 0,
                        },
                    ));
                }
            }
        ));
        self.list_box.add_controller(drag);

        let cancel_drag_controller = gtk::EventControllerKey::new();
        cancel_drag_controller.connect_key_pressed({
            let queue_page = self.to_owned();
            let drag_row = drag_row.clone();
            move |_, key, _, _| {
                if key.to_unicode() == Some('\u{1b}') {
                    dragging.reset_state(&queue_page, &drag_container, &drag_row);
                }
                glib::Propagation::Proceed
            }
        });
        self.list_box.add_controller(cancel_drag_controller);

        let _ = self.drag_row.set(drag_row);
    }
    #[inline]
    fn setup_selection_mode(&self) {
        // IDEA: Rating dropdown button for rating multiple songs at once

        let hold = gtk::GestureLongPress::new();
        hold.connect_pressed(glib::clone!(
            #[weak(rename_to=queue_page)]
            self,
            move |_, x, y| if queue_page.selections.borrow().is_empty() && !Self::should_drag(x) {
                let object_index = queue_page.list_box.row_at_y(y as i32).unwrap().index();
                let queue_item_object =
                    &queue_page.queue_item_objects.borrow()[object_index as usize];
                queue_item_object.set_selected(true);
                queue_page.set_selection_mode(vec![(
                    queue_page.model_index_to_queue(object_index as usize) as u32,
                    QueueItem::clone(queue_item_object.queue_item()),
                )]);
            }
        ));
        self.list_box.add_controller(hold);
    }
    #[inline]
    fn setup_pan_repeat_on_hold(&self) {
        let hold_to_pan_up = gtk::GestureLongPress::new();
        hold_to_pan_up.connect_pressed(glib::clone!(
            #[weak(rename_to = queue_page)]
            self,
            move |_, _, _| queue_page.start_pan_loop(PanLoopDirection::Up)
        ));
        hold_to_pan_up.connect_end(glib::clone!(
            #[weak(rename_to = queue_page)]
            self,
            move |_, _| queue_page.stop_pan_loop()
        ));
        self.pan_up_button.add_controller(hold_to_pan_up);

        let hold_to_pan_down = gtk::GestureLongPress::new();
        hold_to_pan_down.connect_pressed(glib::clone!(
            #[weak(rename_to = queue_page)]
            self,
            move |_, _, _| queue_page.start_pan_loop(PanLoopDirection::Down)
        ));
        hold_to_pan_down.connect_end(glib::clone!(
            #[weak(rename_to = queue_page)]
            self,
            move |_, _| queue_page.stop_pan_loop()
        ));
        self.pan_down_button.add_controller(hold_to_pan_down);
    }
    #[inline]
    fn setup_reset_scroll_button_visibility(&self) {
        self.scrolled_window
            .vadjustment()
            .connect_value_changed(glib::clone!(
                #[weak(rename_to = queue_page)]
                self,
                move |vadjustment| {
                    queue_page.to_playing.set_visible(
                        // Only show the 'Scroll To Playing' button when the item is out of view
                        match queue_page.queue_index_to_model(queue_page.playing_index.get()) {
                            Err(_) => true,
                            Ok(index) => {
                                let scroll_pos = vadjustment.value() as usize;
                                let view_height = queue_page.scrolled_window.height() as usize;
                                let playing_item_pos = index * ROW_HEIGHT
                                    + queue_page.pan_up_button.is_visible() as usize
                                        * PAN_UP_BUTTON_HEIGHT as usize;
                                !(scroll_pos..scroll_pos + view_height - ROW_HEIGHT)
                                    .contains(&playing_item_pos)
                            }
                        },
                    );
                }
            ));
    }

    /// Empties the list model, cancelling any pending background tasks during drop
    #[inline]
    pub fn uninit(&self) {
        self.list_model.get().expect(EXP_INIT).remove_all();
        self.queue_item_objects.take();
    }

    /// Used to verify that `model_index_to_queue` is working correctly
    #[inline]
    #[cfg(feature = "verbose-warnings")]
    fn model_index_to_queue_discrepancy_check(&self, model_index: usize, expected_index: usize) {
        match self.model_index_to_queue(model_index) {
            to_queue_index if to_queue_index != expected_index => {
                eprintln!("Discrepancy between `queue_index_to_model` and `model_index_to_queue`:");
                eprintln!("	`queue_index_to_model({expected_index})`:	{model_index}");
                eprintln!("	`model_index_to_queue({model_index})`:	{to_queue_index}");
                core::hint::cold_path();
            }
            _ => self.queue_index_to_model_discrepancy_check(expected_index, model_index),
        }
    }
    /// Used to verify that `queue_index_to_model` is working correctly
    #[inline]
    #[cfg(feature = "verbose-warnings")]
    fn queue_index_to_model_discrepancy_check(&self, queue_index: usize, expected_index: usize) {
        match self.queue_index_to_model(queue_index) {
            Ok(to_model_index) if to_model_index != expected_index => {
                eprintln!("Discrepancy between `model_index_to_queue` and `queue_index_to_model`:");
                eprintln!("	`model_index_to_queue({expected_index})`:	{queue_index}");
                eprintln!("	`queue_index_to_model({queue_index})`:	{to_model_index}");
                core::hint::cold_path();
            }
            Err(_) => {
                eprintln!("`queue_index_to_model({queue_index})` returned an error");
                core::hint::cold_path();
            }
            _ => (),
        }
    }
}

#[glib::object_subclass]
impl ObjectSubclass for QueuePage {
    const NAME: &str = "MellowQueuePage";
    type Type = super::QueuePage;
    type ParentType = adw::NavigationPage;

    fn class_init(class: &mut Self::Class) {
        class.bind_template();
        class.bind_template_callbacks();
    }

    fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
        obj.init_template();
    }
}
impl ObjectImpl for QueuePage {
    fn constructed(&self) {
        // Remembering the handler IDs so handling can be skipped when needed
        let _ = (self.shuffle_signal_handler).set(self.shuffle_toggle.connect_toggled(|toggle| {
            PlayerRequest::SetShuffle(toggle.is_active()).send();
        }));
        let _ = (self.repeat_signal_handler).set(self.repeat_toggle.connect_toggled(|toggle| {
            PlayerRequest::SetRepeat(toggle.is_active()).send();
        }));

        // FIX: Doesn't work when the queue is first loaded
        self.next_scroll_pos.set(QueueScrollAction::ToPlaying);

        self.setup_model();
        self.setup_drag_and_drop();
        self.setup_selection_mode();
        self.setup_pan_repeat_on_hold();
        self.setup_reset_scroll_button_visibility();
    }
}

impl WidgetImpl for QueuePage {}
impl NavigationPageImpl for QueuePage {}
