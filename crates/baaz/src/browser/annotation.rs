//! Filter pin events at the boundary between the engine and the page UI.
//! The page supplies the hit, but only the host can enter Annotate mode.
use aui_webview::{
    BackendFeature, CertificateInfo, ElementInfo, LinkGesture, PageAutomation,
    PermissionDecision, WebBackend, WebEvent,
};

pub(crate) fn annotation_bridge(backend: Box<dyn WebBackend>) -> Box<dyn WebBackend> {
    Box::new(AnnotationBridge { backend, annotating: false, pending: Vec::new() })
}

struct AnnotationBridge {
    backend: Box<dyn WebBackend>,
    annotating: bool,
    pending: Vec<WebEvent>,
}

impl WebBackend for AnnotationBridge {
    fn set_annotate(&mut self, on: bool) {
        if on != self.annotating {
            // Assign events already queued to the mode that received them.
            self.pending = self.poll_events();
        }
        self.annotating = on;
        self.backend.set_annotate(on);
    }

    fn poll_events(&mut self) -> Vec<WebEvent> {
        let mut events = std::mem::take(&mut self.pending);
        events.extend(self.backend.poll_events().into_iter()
            .filter(|event| self.annotating || !matches!(event, WebEvent::Annotation(_))));
        events
    }

    fn navigate(&mut self, url: &str) {
        self.backend.navigate(url)
    }

    fn back(&mut self) {
        self.backend.back()
    }

    fn forward(&mut self) {
        self.backend.forward()
    }

    fn reload(&mut self) {
        self.backend.reload()
    }

    fn eval(&mut self, js: &str) {
        self.backend.eval(js)
    }

    fn eval_with_result(&mut self, request_id: u64, js: &str) {
        self.backend.eval_with_result(request_id, js)
    }

    fn take_eval_results(&mut self) -> Vec<(u64, Result<String, String>)> {
        self.backend.take_eval_results()
    }

    fn automation(&mut self) -> Option<&mut dyn PageAutomation> {
        self.backend.automation()
    }

    fn can_go_back(&self) -> bool {
        self.backend.can_go_back()
    }

    fn can_go_forward(&self) -> bool {
        self.backend.can_go_forward()
    }

    fn capture(&mut self) {
        self.backend.capture()
    }

    fn capture_stand_in(&mut self) {
        self.backend.capture_stand_in()
    }

    fn is_native(&self) -> bool {
        self.backend.is_native()
    }

    fn set_host(&mut self, window: &gpui::Window) {
        self.backend.set_host(window)
    }

    fn set_bounds(&mut self, origin: (f32, f32), size: (f32, f32)) {
        self.backend.set_bounds(origin, size)
    }

    fn set_corner_radius(&mut self, radius: f32) {
        self.backend.set_corner_radius(radius)
    }

    fn set_holes(&mut self, holes: Vec<[f32; 5]>) {
        self.backend.set_holes(holes)
    }

    fn set_hover_zones(&mut self, zones: Vec<[f32; 4]>) {
        self.backend.set_hover_zones(zones)
    }

    fn certificate(&self) -> Option<CertificateInfo> {
        self.backend.certificate()
    }

    fn set_visible(&mut self, visible: bool) {
        self.backend.set_visible(visible)
    }

    fn set_focused(&mut self, focused: bool) {
        self.backend.set_focused(focused)
    }

    fn holds_keyboard(&self) -> bool {
        self.backend.holds_keyboard()
    }

    fn point_moved(&mut self, at: Option<(f32, f32)>) {
        self.backend.point_moved(at)
    }

    fn point_clicked(&mut self, at: (f32, f32)) {
        self.backend.point_clicked(at)
    }

    fn hovered(&self) -> Option<ElementInfo> {
        self.backend.hovered()
    }

    fn element_info(&self, index: usize) -> Option<ElementInfo> {
        self.backend.element_info(index)
    }

    fn stop(&mut self) {
        self.backend.stop()
    }

    fn set_zoom(&mut self, percent: u16) {
        self.backend.set_zoom(percent)
    }

    fn find(&mut self, query: &str, forward: bool, match_case: bool) {
        self.backend.find(query, forward, match_case)
    }

    fn stop_find(&mut self) {
        self.backend.stop_find()
    }

    fn toggle_devtools(&mut self, at: Option<gpui::Bounds<gpui::Pixels>>) {
        self.backend.toggle_devtools(at)
    }

    fn supports(&self, feature: BackendFeature) -> bool {
        self.backend.supports(feature)
    }

    fn page_frame(&self, dark: bool) -> Option<aui_webview::PageFrame> {
        self.backend.page_frame(dark)
    }

    fn take_popup_backends(&mut self) -> Vec<(String, bool, Box<dyn WebBackend>)> {
        self.backend.take_popup_backends()
    }

    fn take_link_gestures(&mut self) -> Vec<(String, LinkGesture)> {
        self.backend.take_link_gestures()
    }

    fn take_clicked(&mut self) -> bool {
        self.backend.take_clicked()
    }

    fn take_open_requests(&mut self) -> Vec<(String, bool)> {
        self.backend.take_open_requests()
    }

    fn answer_permission(&mut self, id: u64, decision: PermissionDecision) {
        self.backend.answer_permission(id, decision)
    }

    fn cancel_download(&mut self, id: u32) {
        self.backend.cancel_download(id)
    }
}

#[cfg(test)]
mod frame_tests {
    use aui_webview::{PageFrame, WebBackend};

    /// An engine that draws a frame around its page.
    struct Framed;
    impl WebBackend for Framed {
        fn navigate(&mut self, _: &str) {}
        fn back(&mut self) {}
        fn forward(&mut self) {}
        fn reload(&mut self) {}
        fn eval(&mut self, _: &str) {}
        fn set_annotate(&mut self, _: bool) {}
        fn poll_events(&mut self) -> Vec<aui_webview::WebEvent> {
            Vec::new()
        }
        fn page_frame(&self, dark: bool) -> Option<PageFrame> {
            dark.then(|| PageFrame { top: 1.0, radius: 8.0, color: gpui::black() })
        }
    }

    /// Owner, 10 Dec: the stand-in shown while a menu covers the page draws
    /// the engine's frame, so the bridge every Baaz page goes through must
    /// hand the frame on.
    #[test]
    fn the_bridge_hands_on_the_engines_frame() {
        let bridge = super::annotation_bridge(Box::new(Framed));
        assert_eq!(bridge.page_frame(true).map(|f| f.radius), Some(8.0));
        assert_eq!(bridge.page_frame(false), None);
    }
}
