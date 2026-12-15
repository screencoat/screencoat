//! Accessibility hit-testing for element-level auto selection.
//!
//! [`at`] returns the element rectangles under a global point, smallest first,
//! in global monitor units. macOS uses the Accessibility API on the owning
//! process; Windows uses MSAA.

use crate::{Region, WindowInfo};

/// How useful an accessibility hit is as a snap target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ElementRole {
    /// Buttons, fields, links, images, cells — what users usually mean to grab.
    Control,
    /// Static text runs and labels.
    Text,
    /// Groups, scroll areas, toolbars, window chrome.
    Container,
    #[default]
    Unknown,
}

/// One rectangle in the hit-test chain: the element under the pointer first,
/// then its ancestors.
#[derive(Clone, Copy, Debug)]
pub struct ElementHit {
    pub region: Region,
    pub role: ElementRole,
}

#[cfg(target_os = "macos")]
pub use imp::{accessibility_available, request_accessibility};

#[cfg(not(target_os = "macos"))]
pub fn accessibility_available() -> bool {
    cfg!(target_os = "windows")
}

#[cfg(not(target_os = "macos"))]
pub fn request_accessibility() {}

pub(crate) fn at(window: WindowInfo, x: f32, y: f32) -> Vec<ElementHit> {
    imp::at(window, x, y)
}

/// Shared cleanup: keep only sane rectangles that still touch the window.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn keep(region: Region, window: Region) -> bool {
    if region.is_empty() {
        return false;
    }
    let window_area = window.width * window.height;
    let area = region.width * region.height;
    if window_area > 0.0 && area > window_area * 1.5 {
        return false;
    }
    region.x < window.x + window.width
        && region.x + region.width > window.x
        && region.y < window.y + window.height
        && region.y + region.height > window.y
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn same(a: Region, b: Region) -> bool {
    (a.x - b.x).abs() < 0.5
        && (a.y - b.y).abs() < 0.5
        && (a.width - b.width).abs() < 0.5
        && (a.height - b.height).abs() < 0.5
}

/// The MSAA hit-test chain, without COM, so that tests can run it on a fake
/// tree on every platform.
#[cfg(any(target_os = "windows", test))]
mod msaa {
    use super::{ElementHit, ElementRole, Region, keep, same};

    /// `CHILDID_SELF`: the object itself, not one of its simple children.
    pub const CHILDID_SELF: i32 = 0;

    /// The result of `accHitTest` on an object.
    pub enum Hit<A> {
        /// A simple child of the object, or `CHILDID_SELF`.
        Child(i32),
        /// A child object (`VT_DISPATCH`), which can have children of its own.
        Object(A),
        /// The point is outside the object (`VT_EMPTY`).
        Outside,
    }

    /// The `IAccessible` calls the chain uses.
    pub trait Accessible: Sized {
        fn hit_test(&self, x: i32, y: i32) -> Option<Hit<Self>>;
        fn location(&self, child: i32) -> Option<Region>;
        fn role(&self, child: i32) -> ElementRole;
        fn parent(&self) -> Option<Self>;
    }

    /// The element under (`x`, `y`) in `root`, then its ancestors that
    /// touch `window`.
    pub fn chain<A: Accessible>(root: A, x: i32, y: i32, window: Region) -> Vec<ElementHit> {
        let (object, child) = match root.hit_test(x, y) {
            None => return Vec::new(),
            // Outside the client area only the window and its parents apply.
            Some(Hit::Outside) => (root.parent(), CHILDID_SELF),
            Some(hit) => {
                let (object, child) = deepest(root, hit, x, y);
                (Some(object), child)
            }
        };
        let mut elements = Vec::new();
        if let Some(object) = &object
            && child != CHILDID_SELF
            && let Some(region) = object.location(child)
            && keep(region, window)
        {
            elements.push(ElementHit {
                region,
                role: object.role(child),
            });
        }
        // An object without a usable rectangle (a scrolled document taller
        // than the window, the desktop) is skipped; its parents still count.
        let mut current = object;
        for _ in 0..64 {
            let Some(accessible) = current else {
                break;
            };
            if let Some(region) = accessible.location(CHILDID_SELF)
                && keep(region, window)
                && !elements.iter().any(|kept| same(kept.region, region))
            {
                elements.push(ElementHit {
                    region,
                    role: accessible.role(CHILDID_SELF),
                });
            }
            current = accessible.parent();
        }
        elements
    }

    /// Follows `hit` through child objects to the deepest object under the
    /// point, and returns it with the simple child there.
    fn deepest<A: Accessible>(mut object: A, mut hit: Hit<A>, x: i32, y: i32) -> (A, i32) {
        for _ in 0..64 {
            match hit {
                Hit::Child(id) => return (object, id),
                Hit::Object(child) => object = child,
                Hit::Outside => break,
            }
            match object.hit_test(x, y) {
                Some(next) => hit = next,
                None => break,
            }
        }
        (object, CHILDID_SELF)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::{ffi::c_void, ptr};

    use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, kCFBooleanTrue};

    use super::{ElementHit, ElementRole, Region, WindowInfo, keep, same};

    type AXUIElementRef = *const c_void;
    type CFTypeRef = *const c_void;

    #[repr(C)]
    #[derive(Default)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    const AX_VALUE_CG_POINT: u32 = 1;
    const AX_VALUE_CG_SIZE: u32 = 2;
    const AX_VALUE_CG_RECT: u32 = 3;
    const AX_ERROR_SUCCESS: i32 = 0;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: *const c_void,
            value: *mut CFTypeRef,
        ) -> i32;
        fn AXUIElementCopyElementAtPosition(
            application: AXUIElementRef,
            x: f32,
            y: f32,
            element: *mut AXUIElementRef,
        ) -> i32;
        fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> u8;
        fn AXIsProcessTrusted() -> u8;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
        fn CFRelease(value: CFTypeRef);
    }

    /// Core Foundation values returned by the AX functions are +1.
    struct Owned(CFTypeRef);

    impl Owned {
        fn new(value: CFTypeRef) -> Option<Self> {
            (!value.is_null()).then_some(Self(value))
        }

        fn get(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn copy_attr(element: AXUIElementRef, attribute: &str) -> Option<Owned> {
        let key = CFString::from_str(attribute);
        let mut value: CFTypeRef = ptr::null();
        let error = unsafe {
            AXUIElementCopyAttributeValue(
                element,
                CFRetained::as_ptr(&key).cast().as_ptr(),
                &mut value,
            )
        };
        (error == AX_ERROR_SUCCESS)
            .then(|| Owned::new(value))
            .flatten()
    }

    fn string_attr(element: AXUIElementRef, attribute: &str) -> Option<String> {
        let value = copy_attr(element, attribute)?;
        let string = unsafe { &*(value.get() as *const CFString) };
        Some(string.to_string())
    }

    fn point_attr(element: AXUIElementRef, attribute: &str) -> Option<CGPoint> {
        let value = copy_attr(element, attribute)?;
        let mut point = CGPoint::default();
        let ok = unsafe {
            AXValueGetValue(
                value.get(),
                AX_VALUE_CG_POINT,
                (&mut point as *mut CGPoint).cast(),
            )
        };
        (ok != 0).then_some(point)
    }

    fn size_attr(element: AXUIElementRef, attribute: &str) -> Option<CGSize> {
        let value = copy_attr(element, attribute)?;
        let mut size = CGSize::default();
        let ok = unsafe {
            AXValueGetValue(
                value.get(),
                AX_VALUE_CG_SIZE,
                (&mut size as *mut CGSize).cast(),
            )
        };
        (ok != 0).then_some(size)
    }

    fn rect_attr(element: AXUIElementRef, attribute: &str) -> Option<CGRect> {
        let value = copy_attr(element, attribute)?;
        let mut rect = CGRect::default();
        let ok = unsafe {
            AXValueGetValue(
                value.get(),
                AX_VALUE_CG_RECT,
                (&mut rect as *mut CGRect).cast(),
            )
        };
        (ok != 0).then_some(rect)
    }

    fn element_region(element: AXUIElementRef) -> Option<Region> {
        // AXFrame packs position and size into one accessibility call; only
        // fall back to the separate attributes when it is missing or empty.
        if let Some(frame) = rect_attr(element, "AXFrame") {
            let region = Region::new(
                frame.origin.x as f32,
                frame.origin.y as f32,
                frame.size.width as f32,
                frame.size.height as f32,
            );
            if !region.is_empty() {
                return Some(region);
            }
        }
        let (origin, size) = (
            point_attr(element, "AXPosition")?,
            size_attr(element, "AXSize")?,
        );
        let region = Region::new(
            origin.x as f32,
            origin.y as f32,
            size.width as f32,
            size.height as f32,
        );
        (!region.is_empty()).then_some(region)
    }

    fn role_of(ax_role: Option<&str>) -> ElementRole {
        match ax_role {
            Some(
                "AXButton"
                | "AXLink"
                | "AXMenuItem"
                | "AXMenuBarItem"
                | "AXTextField"
                | "AXTextArea"
                | "AXSearchField"
                | "AXImage"
                | "AXCell"
                | "AXListItem"
                | "AXRow"
                | "AXCheckBox"
                | "AXRadioButton"
                | "AXPopUpButton"
                | "AXComboBox"
                | "AXSlider"
                | "AXTab"
                | "AXDisclosureTriangle"
                | "AXMenuButton"
                | "AXSegmentedControl"
                | "AXColorWell"
                | "AXDateField"
                | "AXIncrementor"
                | "AXSwitch"
                | "AXToggle",
            ) => ElementRole::Control,
            Some("AXStaticText") => ElementRole::Text,
            Some(
                "AXGroup" | "AXScrollArea" | "AXToolbar" | "AXSplitter" | "AXSplitGroup"
                | "AXTable" | "AXOutline" | "AXList" | "AXMenu" | "AXMenuBar" | "AXWindow"
                | "AXSheet" | "AXDrawer" | "AXPopover" | "AXLayoutArea" | "AXLayoutItem"
                | "AXWebArea" | "AXApplication",
            ) => ElementRole::Container,
            _ => ElementRole::Unknown,
        }
    }

    pub fn accessibility_available() -> bool {
        unsafe { AXIsProcessTrusted() != 0 }
    }

    /// Ask macOS to show the Accessibility permission prompt. The system only
    /// prompts while the app is untrusted; otherwise this is a no-op.
    pub fn request_accessibility() {
        let key = CFString::from_str("AXTrustedCheckOptionPrompt");
        let Some(value) = (unsafe { kCFBooleanTrue }) else {
            return;
        };
        let options = CFDictionary::<CFString, CFBoolean>::from_slices(&[&*key], &[value]);
        unsafe {
            AXIsProcessTrustedWithOptions(CFRetained::as_ptr(&options).cast().as_ptr());
        }
    }

    pub fn at(window: WindowInfo, x: f32, y: f32) -> Vec<ElementHit> {
        if window.pid == 0 || !accessibility_available() {
            return Vec::new();
        }
        unsafe {
            let Some(application) = Owned::new(AXUIElementCreateApplication(window.pid as i32))
            else {
                return Vec::new();
            };
            let mut hit: AXUIElementRef = ptr::null();
            if AXUIElementCopyElementAtPosition(application.get(), x, y, &mut hit)
                != AX_ERROR_SUCCESS
                || hit.is_null()
            {
                return Vec::new();
            }
            let mut elements: Vec<ElementHit> = Vec::new();
            let mut current = Owned(hit);
            // The hit element first, then its parents up to the window.
            for _ in 0..64 {
                let element = current.get();
                let ax_role = string_attr(element, "AXRole");
                if ax_role.as_deref() == Some("AXApplication") {
                    break;
                }
                if let Some(region) = element_region(element)
                    && keep(region, window.region)
                    && !elements.iter().any(|kept| same(kept.region, region))
                {
                    elements.push(ElementHit {
                        region,
                        role: role_of(ax_role.as_deref()),
                    });
                }
                if ax_role.as_deref() == Some("AXWindow") {
                    break;
                }
                match copy_attr(element, "AXParent") {
                    Some(parent) => current = parent,
                    None => break,
                }
            }
            elements
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::{ffi::c_void, ptr, sync::Once};

    use windows::{
        Win32::{
            Foundation::HWND,
            System::{
                Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, IDispatch},
                Variant::{VARIANT, VT_DISPATCH, VT_I4, VariantClear},
            },
            UI::Accessibility::{AccessibleObjectFromWindow, IAccessible},
        },
        core::Interface,
    };

    use super::msaa::{self, Accessible, CHILDID_SELF, Hit};
    use super::{ElementHit, ElementRole, Region, WindowInfo};

    /// `OBJID_CLIENT`, the accessible object for a window's client area.
    const OBJID_CLIENT: u32 = 0xFFFF_FFFC;

    /// MSAA role ids (`oleacc.h`) grouped by snap usefulness.
    fn role_of(id: i32) -> ElementRole {
        match id as u32 {
            0x2B | 0x1E | 0x0C | 0x2A | 0x28 | 0x1D | 0x22 | 0x1C | 0x2C | 0x2D | 0x2E | 0x2F
            | 0x33 | 0x25 | 0x24 | 0x34 | 0x38 | 0x39 | 0x3A | 0x32 => ElementRole::Control,
            0x29 => ElementRole::Text,
            0x02 | 0x03 | 0x09 | 0x0A | 0x0B | 0x0E | 0x0F | 0x10 | 0x12 | 0x14 | 0x16 | 0x17
            | 0x18 | 0x19 | 0x1A | 0x1B | 0x21 | 0x23 | 0x3B | 0x3C => ElementRole::Container,
            _ => ElementRole::Unknown,
        }
    }

    fn ensure_com() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        });
    }

    fn child_variant(id: i32) -> VARIANT {
        let mut variant = VARIANT::default();
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = id;
        }
        variant
    }

    /// A `VARIANT` returned by MSAA owns strings/objects until cleared.
    struct OwnedVariant(VARIANT);

    impl Drop for OwnedVariant {
        fn drop(&mut self) {
            unsafe {
                let _ = VariantClear(&mut self.0);
            }
        }
    }

    impl Accessible for IAccessible {
        fn hit_test(&self, x: i32, y: i32) -> Option<Hit<Self>> {
            let hit = OwnedVariant(unsafe { self.accHitTest(x, y) }.ok()?);
            let inner = unsafe { &hit.0.Anonymous.Anonymous };
            Some(match inner.vt {
                VT_I4 => Hit::Child(unsafe { inner.Anonymous.lVal }),
                // A child object that is not an `IAccessible` cannot be
                // inspected: the hit is this object.
                VT_DISPATCH => unsafe { inner.Anonymous.pdispVal.as_ref() }
                    .and_then(|object| object.cast().ok())
                    .map_or(Hit::Child(CHILDID_SELF), Hit::Object),
                _ => Hit::Outside,
            })
        }

        fn location(&self, child: i32) -> Option<Region> {
            let (mut x, mut y, mut width, mut height) = (0, 0, 0, 0);
            unsafe {
                self.accLocation(
                    &mut x,
                    &mut y,
                    &mut width,
                    &mut height,
                    &child_variant(child),
                )
                .ok()?;
            }
            (width > 0 && height > 0)
                .then(|| Region::new(x as f32, y as f32, width as f32, height as f32))
        }

        fn role(&self, child: i32) -> ElementRole {
            let Ok(value) = (unsafe { self.get_accRole(&child_variant(child)) }) else {
                return ElementRole::Unknown;
            };
            let value = OwnedVariant(value);
            // Most providers return a `VT_I4` role id; string roles are ignored.
            match i32::try_from(&value.0) {
                Ok(id) => role_of(id),
                Err(_) => ElementRole::Unknown,
            }
        }

        fn parent(&self) -> Option<Self> {
            let parent: IDispatch = unsafe { self.accParent().ok()? };
            parent.cast().ok()
        }
    }

    pub fn at(window: WindowInfo, x: f32, y: f32) -> Vec<ElementHit> {
        if window.id == 0 {
            return Vec::new();
        }
        ensure_com();
        let hwnd = HWND(window.id as usize as *mut c_void);
        let mut raw: *mut c_void = ptr::null_mut();
        let root = unsafe {
            if AccessibleObjectFromWindow(hwnd, OBJID_CLIENT, &IAccessible::IID, &mut raw).is_err()
                || raw.is_null()
            {
                return Vec::new();
            }
            IAccessible::from_raw(raw)
        };
        msaa::chain(root, x.round() as i32, y.round() as i32, window.region)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod imp {
    use super::ElementHit;
    use crate::WindowInfo;

    pub fn at(_: WindowInfo, _: f32, _: f32) -> Vec<ElementHit> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::msaa::{self, Accessible, CHILDID_SELF, Hit};
    use super::{ElementHit, ElementRole, Region, keep, same};

    /// One object of a fake MSAA tree: its rectangle, its parent, its child
    /// objects (`VT_DISPATCH` hits) and its simple children (`VT_I4` hits).
    struct FakeObject {
        region: Region,
        parent: Option<usize>,
        objects: Vec<usize>,
        simple: Vec<Region>,
    }

    #[derive(Clone, Copy)]
    struct Fake<'a> {
        tree: &'a [FakeObject],
        index: usize,
    }

    fn contains(region: Region, x: i32, y: i32) -> bool {
        (region.x..region.x + region.width).contains(&(x as f32))
            && (region.y..region.y + region.height).contains(&(y as f32))
    }

    impl Accessible for Fake<'_> {
        fn hit_test(&self, x: i32, y: i32) -> Option<Hit<Self>> {
            let object = &self.tree[self.index];
            if !contains(object.region, x, y) {
                return Some(Hit::Outside);
            }
            if let Some(&index) = object
                .objects
                .iter()
                .find(|&&index| contains(self.tree[index].region, x, y))
            {
                return Some(Hit::Object(Fake { index, ..*self }));
            }
            let id = object
                .simple
                .iter()
                .position(|region| contains(*region, x, y))
                .map_or(CHILDID_SELF, |position| position as i32 + 1);
            Some(Hit::Child(id))
        }

        fn location(&self, child: i32) -> Option<Region> {
            let object = &self.tree[self.index];
            match child {
                CHILDID_SELF => Some(object.region),
                id => object.simple.get(id as usize - 1).copied(),
            }
        }

        fn role(&self, child: i32) -> ElementRole {
            match child {
                CHILDID_SELF => ElementRole::Container,
                _ => ElementRole::Control,
            }
        }

        fn parent(&self) -> Option<Self> {
            let index = self.tree[self.index].parent?;
            Some(Fake { index, ..*self })
        }
    }

    /// Desktop, window, client area (the root), a pane and a toolbar with
    /// one button, like a Chromium window.
    fn browser_tree() -> Vec<FakeObject> {
        let object = |x, y, width, height, parent, objects| FakeObject {
            region: Region::new(x, y, width, height),
            parent,
            objects,
            simple: Vec::new(),
        };
        let mut tree = vec![
            object(0.0, 0.0, 4000.0, 3000.0, None, vec![1]),
            object(100.0, 100.0, 400.0, 300.0, Some(0), vec![2]),
            object(100.0, 130.0, 400.0, 270.0, Some(1), vec![3]),
            object(110.0, 140.0, 300.0, 200.0, Some(2), vec![4]),
            object(120.0, 150.0, 200.0, 40.0, Some(3), vec![]),
        ];
        tree[4].simple.push(Region::new(130.0, 155.0, 40.0, 30.0));
        tree
    }

    fn regions(hits: &[ElementHit]) -> Vec<Region> {
        hits.iter().map(|hit| hit.region).collect()
    }

    #[test]
    fn a_hit_on_a_child_object_yields_the_deepest_element_and_its_ancestors() {
        let tree = browser_tree();
        let root = Fake {
            tree: &tree,
            index: 2,
        };

        let hits = msaa::chain(root, 140, 160, tree[1].region);
        assert_eq!(
            regions(&hits),
            [
                Region::new(130.0, 155.0, 40.0, 30.0),
                Region::new(120.0, 150.0, 200.0, 40.0),
                Region::new(110.0, 140.0, 300.0, 200.0),
                Region::new(100.0, 130.0, 400.0, 270.0),
                Region::new(100.0, 100.0, 400.0, 300.0),
            ]
        );
        assert_eq!(hits[0].role, ElementRole::Control);
        assert_eq!(hits[1].role, ElementRole::Container);
    }

    #[test]
    fn a_simple_child_of_the_client_area_is_followed_by_the_client_area_and_the_window() {
        let mut tree = browser_tree();
        tree[2].objects.clear();
        tree[2].simple.push(Region::new(400.0, 300.0, 50.0, 20.0));
        let root = Fake {
            tree: &tree,
            index: 2,
        };
        let window = tree[1].region;

        assert_eq!(
            regions(&msaa::chain(root, 410, 305, window)),
            [
                Region::new(400.0, 300.0, 50.0, 20.0),
                Region::new(100.0, 130.0, 400.0, 270.0),
                window,
            ]
        );
        // Above the client area (the title bar) only the window is left.
        assert_eq!(regions(&msaa::chain(root, 140, 110, window)), [window]);
    }

    #[test]
    fn an_ancestor_without_a_usable_rectangle_is_skipped_and_its_parents_are_kept() {
        let mut tree = browser_tree();
        // The pane is a scrolled document much taller than the window.
        tree[3].region = Region::new(110.0, -6000.0, 300.0, 8000.0);
        let root = Fake {
            tree: &tree,
            index: 2,
        };
        let window = tree[1].region;

        assert_eq!(
            regions(&msaa::chain(root, 140, 160, window)),
            [
                Region::new(130.0, 155.0, 40.0, 30.0),
                Region::new(120.0, 150.0, 200.0, 40.0),
                Region::new(100.0, 130.0, 400.0, 270.0),
                window,
            ]
        );
    }

    #[test]
    fn keep_accepts_overlapping_and_rejects_empty_disjoint_or_oversized_rectangles() {
        let window = Region::new(100.0, 100.0, 200.0, 200.0);
        assert!(keep(Region::new(120.0, 120.0, 40.0, 20.0), window));
        assert!(keep(Region::new(50.0, 50.0, 100.0, 100.0), window));
        assert!(!keep(Region::new(0.0, 0.0, 10.0, 10.0), window));
        assert!(!keep(Region::new(100.0, 100.0, 2000.0, 2000.0), window));
        assert!(!keep(Region::new(0.0, 0.0, 0.0, 0.0), window));
    }

    #[test]
    fn same_treats_sub_half_unit_differences_as_one_rectangle() {
        assert!(same(
            Region::new(1.0, 2.0, 3.0, 4.0),
            Region::new(1.2, 2.1, 3.2, 4.2),
        ));
        assert!(!same(
            Region::new(1.0, 2.0, 3.0, 4.0),
            Region::new(1.0, 2.0, 5.0, 4.0),
        ));
    }
}
