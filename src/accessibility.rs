//! UI Automation fragments for controls drawn into the layered Island.
use crate::canvas::Rect;
const UNAVAILABLE: windows::core::HRESULT =
    windows::core::HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32);
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
    IInvokeProvider, IInvokeProvider_Impl, IRangeValueProvider, IRangeValueProvider_Impl,
    IRawElementProviderFragment, IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, NavigateDirection, NavigateDirection_FirstChild,
    NavigateDirection_LastChild, NavigateDirection_NextSibling, NavigateDirection_Parent,
    NavigateDirection_PreviousSibling, ProviderOptions, ProviderOptions_ServerSideProvider,
    UIA_AutomationFocusChangedEventId, UIA_AutomationIdPropertyId, UIA_ButtonControlTypeId,
    UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE, UIA_E_ELEMENTNOTENABLED,
    UIA_E_INVALIDOPERATION, UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId,
    UIA_IsContentElementPropertyId, UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId,
    UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_NamePropertyId,
    UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_PaneControlTypeId, UIA_RangeValuePatternId,
    UIA_SliderControlTypeId, UiaAppendRuntimeId, UiaHostProviderFromHwnd, UiaRaiseAutomationEvent,
    UiaRect, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::core::{IUnknown, IUnknownImpl, Interface, Result, implement};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_APP, WM_GETOBJECT, WM_KILLFOCUS, WM_SETFOCUS,
};

pub(crate) const MESSAGE: u32 = WM_APP + 41;

#[cfg(test)]
thread_local! {
    static SAFE_ARRAY_PUT_FAILURE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static SAFE_ARRAY_DESTROY_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn safe_array_put_element(array: *mut SAFEARRAY, index: i32, value: &i32) -> Result<()> {
    if SAFE_ARRAY_PUT_FAILURE.with(|failure| failure.get()) == Some(index as usize) {
        return Err(E_INVALIDARG.into());
    }
    unsafe { SafeArrayPutElement(array, &index, (value as *const i32).cast()) }
}

#[cfg(not(test))]
fn safe_array_put_element(array: *mut SAFEARRAY, index: i32, value: &i32) -> Result<()> {
    // SAFETY: array is a caller-owned COM SAFEARRAY; index and value point at live stack storage
    // for the synchronous call.
    unsafe { SafeArrayPutElement(array, &index, (value as *const i32).cast()) }
}

fn destroy_safe_array(array: *mut SAFEARRAY) {
    #[cfg(test)]
    SAFE_ARRAY_DESTROY_COUNT.with(|count| count.set(count.get() + 1));
    // SAFETY: array is the caller-created SAFEARRAY (null is accepted by SafeArrayDestroy); destroyed exactly once here.
    unsafe {
        let _ = windows::Win32::System::Ole::SafeArrayDestroy(array);
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    Click(f32, f32),
    Clock,
    Music,
    Settings,
    Seek(f64),
    Focus,
}

#[derive(Clone)]
pub(crate) struct Node {
    pub id: u32,
    pub name: String,
    pub rect: Rect,
    pub enabled: bool,
    pub action: Action,
    pub range: Option<(f64, f64)>,
}
impl Node {
    pub fn button(id: u32, name: impl Into<String>, rect: Rect, enabled: bool) -> Self {
        Self {
            id,
            name: name.into(),
            rect,
            enabled,
            action: Action::Click(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5),
            range: None,
        }
    }
}

#[derive(Default)]
struct Data {
    alive: bool,
    hidden: bool,
    nodes: Vec<Node>,
    name: String,
    origin: (f32, f32),
    scale: f32,
    native_focused: bool,
    focused: Option<u32>,
    pending_focus: Option<Option<u32>>,
    actions: Vec<Action>,
}
impl Data {
    // The outer Option means an event is needed; the inner None identifies the root.
    fn focus(&mut self, id: Option<u32>) -> Option<Option<u32>> {
        if !self.native_focused {
            self.pending_focus = Some(id);
            return None;
        }
        if self.focused == id {
            return None;
        }
        self.focused = id;
        Some(id)
    }

    fn native_focus(&mut self, focused: bool) -> Option<Option<u32>> {
        if !focused || self.hidden {
            self.native_focused = false;
            self.focused = None;
            self.pending_focus = None;
            self.actions
                .retain(|action| !matches!(action, Action::Focus));
            return None;
        }
        if self.native_focused {
            return None;
        }
        self.native_focused = true;
        self.focused = self.pending_focus.take().flatten();
        Some(self.focused)
    }

    fn root_rect(&self) -> Option<Rect> {
        let mut nodes = self.nodes.iter();
        let first = nodes.next()?.rect;
        let mut left = first.x;
        let mut top = first.y;
        let mut right = first.x + first.w;
        let mut bottom = first.y + first.h;
        for node in nodes {
            left = left.min(node.rect.x);
            top = top.min(node.rect.y);
            right = right.max(node.rect.x + node.rect.w);
            bottom = bottom.max(node.rect.y + node.rect.h);
        }
        Some(Rect::new(
            left,
            top,
            (right - left).max(0.0),
            (bottom - top).max(0.0),
        ))
    }
}

static POISON_LOGGED: AtomicBool = AtomicBool::new(false);

/// Locks `Data`, recovering the contents if a previous holder panicked.
/// Decided policy (2026-12-11): recover + log once, never fail silently
/// forever and never panic on the UI thread.
fn lock_data(data: &Mutex<Data>) -> MutexGuard<'_, Data> {
    match data.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            if !POISON_LOGGED.swap(true, Ordering::SeqCst) {
                crate::debug_log::warning!(
                    "a11y",
                    "accessibility data lock poisoned; recovering its contents"
                );
            }
            poisoned.into_inner()
        }
    }
}

fn raise_focus(hwnd: usize, data: &Arc<Mutex<Data>>, target: Option<Option<u32>>) {
    let Some(id) = target else { return };
    let provider: IRawElementProviderSimple = Element {
        hwnd,
        data: data.clone(),
        id,
    }
    .into();
    // UIA can call back into the provider synchronously. Never hold Data's lock here.
    // SAFETY: provider is a live COM object owned for this call; the event id is a UIA constant.
    let _ = unsafe { UiaRaiseAutomationEvent(&provider, UIA_AutomationFocusChangedEventId) };
}

/// Keeps COM initialized (STA) on the UI thread while the Island window
/// lives; the UI Automation provider is marshalled to accessibility clients
/// through this apartment.
pub(crate) struct ComApartment(bool);

impl ComApartment {
    pub(crate) fn initialize() -> Option<Self> {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        // SAFETY: COM is initialized once for this thread and released by Drop.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if result.is_err() {
            crate::report::trouble(&format!("HiyoDyna could not initialize COM: {result:?}"));
            return None;
        }
        // S_FALSE means COM was already initialized on this thread; the
        // earlier initialization owns the matching CoUninitialize.
        Some(Self(result.0 == 0))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: paired with the successful CoInitializeEx above.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

pub(crate) struct Host {
    hwnd: usize,
    data: Arc<Mutex<Data>>,
    // The subclass callback runs on the window's UI thread and rebuilds
    // the Arc from raw parts; Host must never move to another thread,
    // so the type is deliberately !Send + !Sync.
    _ui_thread: std::marker::PhantomData<*mut ()>,
}
impl Host {
    pub fn new(hwnd: windows_sys::Win32::Foundation::HWND) -> Self {
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            scale: 1.0,
            // SAFETY: GetFocus only reads this thread's focus window; hwnd is the host window just passed
            // to new().
            native_focused: unsafe { GetFocus() == hwnd },
            ..Default::default()
        }));
        // SAFETY: hwnd is the host window created on this thread; refdata is the Arc stored in Host and
        // removed in Drop before it dies (see callback).
        unsafe {
            if SetWindowSubclass(hwnd, Some(callback), 41, Arc::as_ptr(&data) as usize) == 0 {
                crate::debug_log::error!(
                    "a11y",
                    "could not install the accessibility subclass: {}",
                    windows::core::Error::from_thread()
                );
            }
        }
        Self {
            hwnd: hwnd as usize,
            data,
            _ui_thread: std::marker::PhantomData,
        }
    }
    pub fn update(&self, name: String, nodes: Vec<Node>, scale: f32) {
        let target = {
            let mut data = lock_data(&self.data);
            data.nodes = nodes;
            data.name = name;
            data.scale = scale;
            if let Some(Some(id)) = data.pending_focus
                && !data.nodes.iter().any(|n| n.id == id && n.enabled)
            {
                data.pending_focus = None;
            }
            if data
                .focused
                .is_some_and(|id| !data.nodes.iter().any(|n| n.id == id && n.enabled))
            {
                data.focus(None)
            } else {
                None
            }
        };
        raise_focus(self.hwnd, &self.data, target);
    }
    pub fn set_hidden(&self, hidden: bool) {
        let mut data = lock_data(&self.data);
        data.hidden = hidden;
        if hidden {
            data.native_focus(false);
            data.actions.clear();
        }
    }
    pub fn origin(&self, x: i32, y: i32) {
        lock_data(&self.data).origin = (x as f32, y as f32);
    }
    pub fn take_actions(&self) -> Vec<Action> {
        std::mem::take(&mut lock_data(&self.data).actions)
    }
    pub fn focus_next(&self, backwards: bool) {
        let target = {
            let mut d = lock_data(&self.data);
            if d.hidden || !d.native_focused {
                return;
            }
            let nodes: Vec<_> = d.nodes.iter().filter(|n| n.enabled).map(|n| n.id).collect();
            if nodes.is_empty() {
                return;
            }
            let current = d.focused.and_then(|id| nodes.iter().position(|n| *n == id));
            let index = match (current, backwards) {
                (Some(i), true) => (i + nodes.len() - 1) % nodes.len(),
                (Some(i), false) => (i + 1) % nodes.len(),
                (None, true) => nodes.len() - 1,
                (None, false) => 0,
            };
            d.focus(Some(nodes[index]))
        };
        raise_focus(self.hwnd, &self.data, target);
    }
    pub fn activate(&self) {
        let mut d = lock_data(&self.data);
        if d.hidden {
            return;
        }
        let action = d
            .nodes
            .iter()
            .find(|n| Some(n.id) == d.focused && n.enabled)
            .map(|n| n.action.clone());
        if let Some(action) = action {
            d.actions.push(action);
            // SAFETY: hwnd is this thread's live window; PostMessageW is asynchronous and carries only
            // scalar parameters.
            if unsafe { PostMessageW(self.hwnd as _, MESSAGE, 0, 0) } == 0 {
                d.actions.pop();
            }
        }
    }
    pub fn focus_rect(&self) -> Option<Rect> {
        let d = lock_data(&self.data);
        if d.hidden {
            return None;
        }
        d.nodes
            .iter()
            .find(|n| Some(n.id) == d.focused)
            .map(|n| n.rect)
    }
    pub fn clear_focus(&self) {
        let target = {
            let mut d = lock_data(&self.data);
            d.pending_focus = None;
            if d.native_focused {
                d.focus(None)
            } else {
                None
            }
        };
        raise_focus(self.hwnd, &self.data, target);
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        {
            let mut d = lock_data(&self.data);
            d.alive = false;
            d.nodes.clear();
        }
        // SAFETY: pairs the SetWindowSubclass in new() on the same UI thread; after this returns the
        // callback can no longer run.
        unsafe {
            if RemoveWindowSubclass(self.hwnd as _, Some(callback), 41) == 0 {
                crate::debug_log::error!(
                    "a11y",
                    "could not remove the accessibility subclass: {}",
                    windows::core::Error::from_thread()
                );
            }
        }
    }
}

unsafe extern "system" fn callback(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    data: usize,
) -> isize {
    if (message == WM_GETOBJECT && lparam as i32 == UiaRootObjectId)
        || message == WM_SETFOCUS
        || message == WM_KILLFOCUS
    {
        let ptr = data as *const Mutex<Data>;
        // SAFETY: Host keeps this allocation alive until the subclass is removed on the UI thread.
        let data = unsafe {
            Arc::increment_strong_count(ptr);
            Arc::from_raw(ptr)
        };
        if message != WM_GETOBJECT {
            let target = lock_data(&data).native_focus(message == WM_SETFOCUS);
            raise_focus(hwnd as usize, &data, target);
            // SAFETY: standard subclass forwarding with the message's own parameters.
            return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        }
        let provider: IRawElementProviderSimple = Element {
            hwnd: hwnd as usize,
            data,
            id: None,
        }
        .into();
        // SAFETY: provider wraps the reconstructed Arc for this call; wparam/lparam are the
        // system-supplied WM_GETOBJECT values.
        return unsafe {
            UiaReturnRawElementProvider(HWND(hwnd), WPARAM(wparam), LPARAM(lparam), &provider)
        }
        .0;
    }
    // SAFETY: standard subclass forwarding with the message's own parameters.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IInvokeProvider,
    IRangeValueProvider
)]
struct Element {
    hwnd: usize,
    data: Arc<Mutex<Data>>,
    id: Option<u32>,
}
impl Element {
    fn node(&self) -> Result<Node> {
        let d = lock_data(&self.data);
        if !d.alive || d.hidden {
            return Err(UNAVAILABLE.into());
        }
        d.nodes
            .iter()
            .find(|n| Some(n.id) == self.id)
            .cloned()
            .ok_or_else(|| UNAVAILABLE.into())
    }
    fn fragment(&self, id: Option<u32>) -> IRawElementProviderFragment {
        Element {
            hwnd: self.hwnd,
            data: self.data.clone(),
            id,
        }
        .into()
    }
    fn send(&self, action: Action) -> Result<()> {
        let mut d = lock_data(&self.data);
        if !d.alive || d.hidden {
            return Err(UNAVAILABLE.into());
        }
        if d.actions.len() >= 16 {
            // A full queue means the island is not draining actions; report
            // the failure so assistive tools know the activation was dropped
            // instead of seeing a silent no-op success.
            return Err(windows::core::HRESULT(UIA_E_INVALIDOPERATION as i32).into());
        }
        d.actions.push(action);
        // SAFETY: hwnd is this thread's live window; PostMessageW is asynchronous and carries only
        // scalar parameters.
        if unsafe { PostMessageW(self.hwnd as _, MESSAGE, 0, 0) } == 0 {
            d.actions.pop();
            return Err(windows::core::Error::from_thread());
        }
        Ok(())
    }
}
impl IRawElementProviderSimple_Impl for Element_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }
    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> Result<IUnknown> {
        if self.id.is_none() {
            return Err(windows::core::Error::empty());
        }
        let node = self.node()?;
        if id == UIA_InvokePatternId && node.range.is_none() {
            return self.to_interface::<IInvokeProvider>().cast();
        }
        if id == UIA_RangeValuePatternId && node.range.is_some() {
            return self.to_interface::<IRangeValueProvider>().cast();
        }
        Err(windows::core::Error::empty())
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        if self.id.is_none() {
            let d = lock_data(&self.data);
            return Ok(if id == UIA_NamePropertyId {
                VARIANT::from(d.name.as_str())
            } else if id == UIA_ControlTypePropertyId {
                VARIANT::from(UIA_PaneControlTypeId.0)
            } else if id == UIA_HasKeyboardFocusPropertyId {
                VARIANT::from(!d.hidden && d.native_focused && d.focused.is_none())
            } else if id == UIA_IsKeyboardFocusablePropertyId || id == UIA_IsEnabledPropertyId {
                VARIANT::from(d.alive && !d.hidden)
            } else if id == UIA_IsOffscreenPropertyId {
                VARIANT::from(d.hidden)
            } else {
                VARIANT::default()
            });
        }
        let node = self.node()?;
        Ok(if id == UIA_NamePropertyId {
            VARIANT::from(node.name.as_str())
        } else if id == UIA_ControlTypePropertyId {
            VARIANT::from(if node.range.is_some() {
                UIA_SliderControlTypeId.0
            } else {
                UIA_ButtonControlTypeId.0
            })
        } else if id == UIA_IsEnabledPropertyId || id == UIA_IsKeyboardFocusablePropertyId {
            VARIANT::from(node.enabled)
        } else if id == UIA_IsControlElementPropertyId || id == UIA_IsContentElementPropertyId {
            VARIANT::from(true)
        } else if id == UIA_HasKeyboardFocusPropertyId {
            VARIANT::from({
                let d = lock_data(&self.data);
                d.native_focused && d.focused == self.id
            })
        } else if id == UIA_AutomationIdPropertyId {
            VARIANT::from(format!("island-{}", node.id).as_str())
        } else {
            VARIANT::default()
        })
    }
    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        if self.id.is_none() {
            // SAFETY: hwnd is this provider's live host window.
            unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as _)) }
        } else {
            Err(windows::core::Error::empty())
        }
    }
}
impl IRawElementProviderFragment_Impl for Element_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let d = lock_data(&self.data);
        if !d.alive || d.hidden {
            return Err(UNAVAILABLE.into());
        }
        let target = if self.id.is_none() {
            if direction == NavigateDirection_FirstChild {
                d.nodes.first().map(|n| n.id)
            } else if direction == NavigateDirection_LastChild {
                d.nodes.last().map(|n| n.id)
            } else {
                None
            }
        } else if direction == NavigateDirection_Parent {
            return Ok(self.fragment(None));
        } else if let Some(index) = d.nodes.iter().position(|n| Some(n.id) == self.id) {
            if direction == NavigateDirection_NextSibling {
                d.nodes.get(index + 1).map(|n| n.id)
            } else if direction == NavigateDirection_PreviousSibling {
                index
                    .checked_sub(1)
                    .and_then(|i| d.nodes.get(i))
                    .map(|n| n.id)
            } else {
                None
            }
        } else {
            None
        };
        target
            .map(|id| self.fragment(Some(id)))
            .ok_or_else(windows::core::Error::empty)
    }
    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let Some(id) = self.id else {
            return Ok(null_mut());
        };
        // SAFETY: the created array's ownership transfers to the runtime id; destroyed on every failure
        // path below.
        unsafe {
            let array = SafeArrayCreateVector(VT_I4, 0, 2);
            if array.is_null() {
                return Err(E_NOTIMPL.into());
            }
            for (index, value) in [UiaAppendRuntimeId as i32, id as i32]
                .into_iter()
                .enumerate()
            {
                if let Err(error) = safe_array_put_element(array, index as i32, &value) {
                    destroy_safe_array(array);
                    return Err(error);
                }
            }
            Ok(array)
        }
    }
    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let d = lock_data(&self.data);
        if !d.alive || d.hidden {
            return Err(UNAVAILABLE.into());
        }
        let node = self
            .id
            .and_then(|id| d.nodes.iter().find(|n| n.id == id).cloned());
        // The fragment root has no node of its own; reporting a zero rect
        // would make magnifiers and screen readers treat the whole island as
        // a single invisible point. Its extent is the union of the nodes.
        let rect = match (self.id, node) {
            (None, _) => d.root_rect().unwrap_or_default(),
            (_, node) => node.map_or(Rect::default(), |n| n.rect),
        };
        Ok(UiaRect {
            left: f64::from(d.origin.0 + rect.x * d.scale),
            top: f64::from(d.origin.1 + rect.y * d.scale),
            width: f64::from(rect.w * d.scale),
            height: f64::from(rect.h * d.scale),
        })
    }
    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(null_mut())
    }
    fn SetFocus(&self) -> Result<()> {
        let target = {
            let mut d = lock_data(&self.data);
            if !d.alive || d.hidden {
                return Err(UNAVAILABLE.into());
            }
            if let Some(id) = self.id {
                let node = d.nodes.iter().find(|n| n.id == id).ok_or(UNAVAILABLE)?;
                if !node.enabled {
                    return Err(windows::core::HRESULT(UIA_E_ELEMENTNOTENABLED as i32).into());
                }
            }
            let previous_focused = d.focused;
            let previous_pending = d.pending_focus;
            let previous_action_count = d.actions.len();
            // Queue the native request atomically with its virtual target, so the UI
            // thread cannot receive WM_SETFOCUS before the target is available.
            if !d
                .actions
                .iter()
                .any(|action| matches!(action, Action::Focus))
            {
                if d.actions.len() >= 16 {
                    return Err(windows::core::HRESULT(UIA_E_INVALIDOPERATION as i32).into());
                }
                d.actions.push(Action::Focus);
            }
            let target = d.focus(self.id);
            // SAFETY: hwnd is this thread's live window; PostMessageW is asynchronous and carries only
            // scalar parameters.
            if unsafe { PostMessageW(self.hwnd as _, MESSAGE, 0, 0) } == 0 {
                d.focused = previous_focused;
                d.pending_focus = previous_pending;
                d.actions.truncate(previous_action_count);
                return Err(windows::core::Error::from_thread());
            }
            target
        };
        raise_focus(self.hwnd, &self.data, target);
        Ok(())
    }
    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Element {
            hwnd: self.hwnd,
            data: self.data.clone(),
            id: None,
        }
        .into())
    }
}
impl IRawElementProviderFragmentRoot_Impl for Element_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let d = lock_data(&self.data);
        if !d.alive || d.hidden {
            return Err(UNAVAILABLE.into());
        }
        let point = (
            (x as f32 - d.origin.0) / d.scale,
            (y as f32 - d.origin.1) / d.scale,
        );
        if !d
            .root_rect()
            .is_some_and(|rect| rect.contains(point.0, point.1))
        {
            return Err(windows::core::Error::empty());
        }
        let id = d
            .nodes
            .iter()
            .find(|n| n.rect.contains(point.0, point.1))
            .map(|n| n.id);
        Ok(self.fragment(id))
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let d = lock_data(&self.data);
        if !d.alive || d.hidden {
            return Err(UNAVAILABLE.into());
        }
        if !d.native_focused {
            return Err(windows::core::Error::empty());
        }
        Ok(self.fragment(d.focused))
    }
}
impl IInvokeProvider_Impl for Element_Impl {
    fn Invoke(&self) -> Result<()> {
        let node = self.node()?;
        if !node.enabled {
            return Err(windows::core::HRESULT(UIA_E_ELEMENTNOTENABLED as i32).into());
        }
        self.send(node.action)
    }
}
impl IRangeValueProvider_Impl for Element_Impl {
    fn SetValue(&self, value: f64) -> Result<()> {
        let node = self.node()?;
        let (_, max) = node.range.ok_or(E_INVALIDARG)?;
        if !node.enabled || !value.is_finite() || !(0.0..=max).contains(&value) {
            return Err(E_INVALIDARG.into());
        }
        self.send(Action::Seek(value))
    }
    fn Value(&self) -> Result<f64> {
        Ok(self.node()?.range.ok_or(E_INVALIDARG)?.0)
    }
    fn IsReadOnly(&self) -> Result<windows::core::BOOL> {
        Ok((!self.node()?.enabled).into())
    }
    fn Maximum(&self) -> Result<f64> {
        Ok(self.node()?.range.ok_or(E_INVALIDARG)?.1)
    }
    fn Minimum(&self) -> Result<f64> {
        Ok(0.0)
    }
    fn LargeChange(&self) -> Result<f64> {
        Ok(10.0)
    }
    fn SmallChange(&self) -> Result<f64> {
        Ok(5.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestWindow(windows_sys::Win32::Foundation::HWND);

    impl TestWindow {
        fn new() -> Self {
            use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP};
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    "STATIC"
                        .encode_utf16()
                        .chain(Some(0))
                        .collect::<Vec<_>>()
                        .as_ptr(),
                    std::ptr::null(),
                    WS_POPUP,
                    0,
                    0,
                    20,
                    20,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            Self(hwnd)
        }

        fn destroyed() -> usize {
            let window = Self::new();
            let hwnd = window.0 as usize;
            drop(window);
            hwnd
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
        }
    }

    #[test]
    fn com_apartment_guard_initializes_and_releases() {
        let apartment =
            super::ComApartment::initialize().expect("COM initializes on the test thread");
        drop(apartment);
        // The release must let a later initialization succeed on this thread.
        let again = super::ComApartment::initialize().expect("COM initializes again after release");
        drop(again);
    }

    #[test]
    fn accessible_focus_waits_for_native_focus() {
        let window = TestWindow::new();
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            nodes: vec![Node::button(1, "Play", Rect::default(), true)],
            ..Default::default()
        }));
        let provider: IRawElementProviderFragment = Element {
            hwnd: window.0 as usize,
            data: data.clone(),
            id: Some(1),
        }
        .into();
        unsafe { provider.SetFocus() }.unwrap();
        let d = data.lock().unwrap();
        assert_eq!(
            d.focused, None,
            "a posted request has not acquired native focus"
        );
        assert!(matches!(d.actions.as_slice(), [Action::Focus]));
    }

    #[test]
    fn bounding_rectangle_hidden_element_is_unavailable() {
        let provider: IRawElementProviderFragment = Element {
            hwnd: 0,
            data: Arc::new(Mutex::new(Data {
                alive: true,
                hidden: true,
                nodes: vec![Node::button(
                    1,
                    "Play",
                    Rect::new(10.0, 20.0, 30.0, 40.0),
                    true,
                )],
                ..Default::default()
            })),
            id: Some(1),
        }
        .into();
        assert!(unsafe { provider.BoundingRectangle() }.is_err());
    }

    #[test]
    fn bounding_rectangle_dead_root_is_unavailable() {
        let provider: IRawElementProviderFragment = Element {
            hwnd: 0,
            data: Arc::new(Mutex::new(Data {
                alive: false,
                nodes: vec![Node::button(
                    1,
                    "Play",
                    Rect::new(10.0, 20.0, 30.0, 40.0),
                    true,
                )],
                ..Default::default()
            })),
            id: None,
        }
        .into();
        assert!(unsafe { provider.BoundingRectangle() }.is_err());
    }

    // Host is !Send + !Sync by construction (PhantomData<*mut ()> in the
    // struct): a compile-fail assertion cannot live in a passing test
    // suite, so the pin is structural — moving a Host to another thread
    // fails to compile, which is exactly the F02 invariant.
    #[test]
    fn lock_data_recovers_poisoned_lock_once() {
        super::POISON_LOGGED.store(false, std::sync::atomic::Ordering::SeqCst);
        let data = Arc::new(Mutex::new(Data::default()));
        let cloned = data.clone();
        let joined = std::thread::spawn(move || {
            let _guard = cloned.lock().unwrap();
            panic!("poison the accessibility data lock");
        })
        .join();
        assert!(joined.is_err());
        let mut guard = super::lock_data(&data);
        guard.alive = true;
        assert!(super::POISON_LOGGED.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn accessible_root_has_no_focused_fragment_without_native_focus() {
        let provider: IRawElementProviderFragmentRoot = Element {
            hwnd: 0,
            data: Arc::new(Mutex::new(Data {
                alive: true,
                focused: Some(1),
                ..Default::default()
            })),
            id: None,
        }
        .into();
        assert!(unsafe { provider.GetFocus() }.is_err());
    }

    #[test]
    fn focus_notifications_follow_native_focus_and_suppress_duplicates() {
        let mut d = Data::default();
        assert_eq!(d.focus(Some(1)), None);
        assert_eq!(d.focused, None);
        assert_eq!(d.native_focus(true), Some(Some(1)));
        assert_eq!(d.focused, Some(1));
        assert_eq!(d.native_focus(true), None);
        assert_eq!(d.focus(Some(1)), None);
        assert_eq!(d.focus(Some(2)), Some(Some(2)));
        assert_eq!(d.focus(None), Some(None));
        assert_eq!(d.focus(None), None);
    }

    #[test]
    fn native_focus_loss_clears_virtual_focus_and_pending_requests() {
        let mut d = Data::default();
        d.focus(Some(1));
        d.native_focus(true);
        d.actions = vec![Action::Focus, Action::Music];
        assert_eq!(d.native_focus(false), None);
        assert_eq!(d.focused, None);
        assert_eq!(d.pending_focus, None);
        assert!(matches!(d.actions.as_slice(), [Action::Music]));
        assert_eq!(d.native_focus(true), Some(None));
        d.native_focus(false);
        d.focus(Some(2));
        d.native_focus(false);
        assert_eq!(d.native_focus(true), Some(None));
    }

    #[test]
    fn incidental_native_focus_does_not_hold_the_island_open() {
        // Closing a tray menu or an owned dialog leaves native focus on the
        // Island without focusing an accessible item. Hover treats only an
        // accessible focus ring as keyboard navigation, so the pointer may
        // collapse the panel afterwards.
        let host = Host {
            hwnd: 0,
            data: Arc::new(Mutex::new(Data {
                alive: true,
                nodes: vec![Node::button(1, "Play", Rect::default(), true)],
                native_focused: true,
                focused: None,
                ..Default::default()
            })),
            _ui_thread: std::marker::PhantomData,
        };
        assert!(host.focus_rect().is_none());
        host.data.lock().unwrap().focused = Some(1);
        assert!(host.focus_rect().is_some());
    }

    #[test]
    fn accessible_focus_properties_require_native_ownership() {
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            focused: Some(1),
            nodes: vec![Node::button(1, "Play", Rect::default(), true)],
            ..Default::default()
        }));
        let child: IRawElementProviderSimple = Element {
            hwnd: 0,
            data: data.clone(),
            id: Some(1),
        }
        .into();
        let root: IRawElementProviderSimple = Element {
            hwnd: 0,
            data: data.clone(),
            id: None,
        }
        .into();
        let focused = |provider: &IRawElementProviderSimple| {
            bool::try_from(
                &unsafe { provider.GetPropertyValue(UIA_HasKeyboardFocusPropertyId) }.unwrap(),
            )
            .unwrap()
        };
        assert!(!focused(&child));
        assert!(!focused(&root));
        data.lock().unwrap().native_focused = true;
        assert!(focused(&child));
        assert!(!focused(&root));
        data.lock().unwrap().focus(None);
        assert!(!focused(&child));
        assert!(focused(&root));
        data.lock().unwrap().native_focus(false);
        assert!(!focused(&child));
        assert!(!focused(&root));
    }

    #[test]
    fn accessible_focus_rejects_unavailable_and_disabled_targets() {
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            nodes: vec![Node::button(1, "Play", Rect::default(), false)],
            ..Default::default()
        }));
        let provider: IRawElementProviderFragment = Element {
            hwnd: 0,
            data: data.clone(),
            id: Some(1),
        }
        .into();
        assert!(unsafe { provider.SetFocus() }.is_err());
        data.lock().unwrap().nodes.clear();
        assert!(unsafe { provider.SetFocus() }.is_err());
        let mut d = data.lock().unwrap();
        assert_eq!(d.pending_focus, None);
        assert!(d.actions.is_empty());
        d.alive = false;
        drop(d);
        assert!(unsafe { provider.SetFocus() }.is_err());
    }

    #[test]
    fn updating_nodes_discards_removed_pending_focus() {
        let host = Host {
            hwnd: 0,
            data: Arc::new(Mutex::new(Data {
                alive: true,
                nodes: vec![Node::button(1, "Play", Rect::default(), true)],
                ..Default::default()
            })),
            _ui_thread: std::marker::PhantomData,
        };
        host.data.lock().unwrap().focus(Some(1));
        host.update("Island".into(), vec![], 1.0);
        assert_eq!(host.data.lock().unwrap().native_focus(true), Some(None));
    }

    #[test]
    fn hiding_discards_queued_actions_and_rejects_cached_providers_until_restored() {
        let window = TestWindow::new();
        let host = Host {
            hwnd: window.0 as usize,
            data: Arc::new(Mutex::new(Data {
                alive: true,
                nodes: vec![Node::button(1, "Play", Rect::default(), true)],
                native_focused: true,
                focused: Some(1),
                pending_focus: Some(Some(1)),
                actions: vec![Action::Focus, Action::Seek(20.0)],
                ..Default::default()
            })),
            _ui_thread: std::marker::PhantomData,
        };
        let root: IRawElementProviderFragment = Element {
            hwnd: window.0 as usize,
            data: host.data.clone(),
            id: None,
        }
        .into();
        let child: IInvokeProvider = Element {
            hwnd: window.0 as usize,
            data: host.data.clone(),
            id: Some(1),
        }
        .into();
        host.set_hidden(true);
        assert!(host.take_actions().is_empty());
        assert!(host.focus_rect().is_none());
        assert!(unsafe { root.SetFocus() }.is_err());
        assert!(unsafe { child.Invoke() }.is_err());
        assert_eq!(host.data.lock().unwrap().native_focus(true), None);
        host.focus_next(false);
        host.activate();
        assert!(host.take_actions().is_empty());
        assert_eq!(host.data.lock().unwrap().pending_focus, None);
        host.set_hidden(false);
        unsafe { child.Invoke() }.unwrap();
        assert!(matches!(
            host.take_actions().as_slice(),
            [Action::Click(_, _)]
        ));
        unsafe { root.SetFocus() }.unwrap();
        assert!(matches!(host.take_actions().as_slice(), [Action::Focus]));
    }

    #[test]
    fn accessible_transport_enforces_disabled_state_and_queues_enabled_action() {
        let window = TestWindow::new();
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            nodes: vec![Node::button(
                1,
                "Next track",
                Rect::new(10.0, 10.0, 40.0, 40.0),
                false,
            )],
            ..Default::default()
        }));
        let provider: IInvokeProvider = Element {
            hwnd: window.0 as usize,
            data: data.clone(),
            id: Some(1),
        }
        .into();
        assert!(unsafe { provider.Invoke() }.is_err());
        data.lock().unwrap().nodes[0].enabled = true;
        unsafe { provider.Invoke() }.unwrap();
        assert_eq!(data.lock().unwrap().actions.len(), 1);
        data.lock().unwrap().alive = false;
        assert!(unsafe { provider.Invoke() }.is_err());
    }

    #[test]
    fn accessible_seek_rejects_nonfinite_and_out_of_range_values() {
        let window = TestWindow::new();
        let mut node = Node::button(7, "Playback position", Rect::default(), true);
        node.range = Some((10.0, 200.0));
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            nodes: vec![node],
            ..Default::default()
        }));
        let provider: IRangeValueProvider = Element {
            hwnd: window.0 as usize,
            data: data.clone(),
            id: Some(7),
        }
        .into();
        assert!(unsafe { provider.SetValue(f64::NAN) }.is_err());
        assert!(unsafe { provider.SetValue(201.0) }.is_err());
        unsafe { provider.SetValue(50.0) }.unwrap();
        assert!(matches!(
            data.lock().unwrap().actions.first(),
            Some(Action::Seek(50.0))
        ));
    }

    #[test]
    fn point_queries_outside_the_root_return_no_provider() {
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            scale: 1.0,
            nodes: vec![
                Node::button(1, "First", Rect::new(0.0, 0.0, 10.0, 10.0), true),
                Node::button(2, "Second", Rect::new(20.0, 20.0, 10.0, 10.0), true),
            ],
            ..Default::default()
        }));
        let root: IRawElementProviderFragmentRoot = Element {
            hwnd: 0,
            data,
            id: None,
        }
        .into();
        let gap = unsafe { root.ElementProviderFromPoint(15.0, 15.0) }.unwrap();
        assert!(
            unsafe { gap.GetRuntimeId() }.unwrap().is_null(),
            "a gap inside the root bounds still belongs to the root"
        );
        assert!(
            unsafe { root.ElementProviderFromPoint(100.0, 100.0) }.is_err(),
            "an outside point must not be clamped to the Island root"
        );
    }

    #[test]
    fn disabled_controls_are_not_keyboard_focusable() {
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            nodes: vec![Node::button(1, "Next", Rect::default(), false)],
            ..Default::default()
        }));
        let provider: IRawElementProviderSimple = Element {
            hwnd: 0,
            data: data.clone(),
            id: Some(1),
        }
        .into();
        let focusable = || {
            bool::try_from(
                &unsafe { provider.GetPropertyValue(UIA_IsKeyboardFocusablePropertyId) }.unwrap(),
            )
            .unwrap()
        };
        assert!(!focusable());
        data.lock().unwrap().nodes[0].enabled = true;
        assert!(focusable());
    }

    #[test]
    fn failed_invoke_post_rolls_back_the_queued_action() {
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            nodes: vec![Node::button(1, "Play", Rect::default(), true)],
            ..Default::default()
        }));
        let provider: IInvokeProvider = Element {
            hwnd: TestWindow::destroyed(),
            data: data.clone(),
            id: Some(1),
        }
        .into();
        assert!(unsafe { provider.Invoke() }.is_err());
        assert!(data.lock().unwrap().actions.is_empty());
    }

    #[test]
    fn failed_focus_post_rolls_back_focus_and_action_state() {
        let data = Arc::new(Mutex::new(Data {
            alive: true,
            nodes: vec![Node::button(1, "Play", Rect::default(), true)],
            ..Default::default()
        }));
        let provider: IRawElementProviderFragment = Element {
            hwnd: TestWindow::destroyed(),
            data: data.clone(),
            id: Some(1),
        }
        .into();
        assert!(unsafe { provider.SetFocus() }.is_err());
        let d = data.lock().unwrap();
        assert_eq!(d.focused, None);
        assert_eq!(d.pending_focus, None);
        assert!(d.actions.is_empty());
    }

    #[test]
    fn failed_runtime_id_insert_destroys_the_safe_array() {
        SAFE_ARRAY_DESTROY_COUNT.with(|count| count.set(0));
        SAFE_ARRAY_PUT_FAILURE.with(|failure| failure.set(Some(1)));
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                SAFE_ARRAY_PUT_FAILURE.with(|failure| failure.set(None));
            }
        }
        let _reset = Reset;
        let provider: IRawElementProviderFragment = Element {
            hwnd: 0,
            data: Arc::new(Mutex::new(Data {
                alive: true,
                ..Default::default()
            })),
            id: Some(7),
        }
        .into();
        let result = unsafe { provider.GetRuntimeId() };
        if let Ok(array) = &result {
            unsafe {
                let _ = windows::Win32::System::Ole::SafeArrayDestroy(*array);
            };
        }
        assert!(result.is_err(), "the second inserted value must fail");
        assert_eq!(SAFE_ARRAY_DESTROY_COUNT.with(|count| count.get()), 1);
    }

    #[test]
    fn failed_host_activation_post_rolls_back_the_queued_action() {
        let host = Host {
            hwnd: TestWindow::destroyed(),
            data: Arc::new(Mutex::new(Data {
                alive: true,
                nodes: vec![Node::button(1, "Play", Rect::default(), true)],
                focused: Some(1),
                ..Default::default()
            })),
            _ui_thread: std::marker::PhantomData,
        };
        host.activate();
        assert!(host.data.lock().unwrap().actions.is_empty());
    }
}
