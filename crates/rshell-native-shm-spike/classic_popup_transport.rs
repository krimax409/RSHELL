//! An xdg popup parented by an existing, mapped layer-shell bar on the same connection.
//! The caller owns dispatch, painted buffers, focus policy, and bottom-to-top teardown.
use std::{fmt, num::NonZeroU32};
use wayland_client::{
    Dispatch, Proxy, QueueHandle,
    protocol::{wl_compositor, wl_seat, wl_surface},
};
use wayland_protocols::{
    wp::viewporter::client::{wp_viewport, wp_viewporter},
    xdg::shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_wm_base},
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PopupId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AnchorRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LogicalSize {
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Placement {
    pub x: i32,
    pub y: i32,
    pub size: LogicalSize,
}

/// Short-lived proof supplied by the dispatcher, not a way to validate a Wayland serial.
/// Construct and consume synchronously in the triggering button event. The serial must
/// come from a genuine press on the mapped parent bar with this seat/connection, not
/// pointer enter, a cached serial, or a button press received by another client.
pub(crate) struct Grab<'a> {
    seat: &'a wl_seat::WlSeat,
    serial: NonZeroU32,
}

impl<'a> Grab<'a> {
    pub(crate) fn from_button(seat: &'a wl_seat::WlSeat, serial: NonZeroU32) -> Self {
        Self { seat, serial }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PopupError {
    DeadProxy,
    InvalidAnchor,
    InvalidSize,
    InvalidConfigure,
    MissingPlacement,
}

impl fmt::Display for PopupError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::DeadProxy => "Wayland popup proxy is no longer live",
            Self::InvalidAnchor => "popup anchor is not a positive bar-local rectangle",
            Self::InvalidSize => "popup logical size is not positive",
            Self::InvalidConfigure => "compositor returned nonpositive popup geometry",
            Self::MissingPlacement => "initial xdg_surface configure omitted popup geometry",
        })
    }
}
impl std::error::Error for PopupError {}

pub(crate) struct Popup {
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: xdg_surface::XdgSurface,
    pub role: xdg_popup::XdgPopup,
    pub viewport: Option<wp_viewport::WpViewport>,
    pending: Option<Placement>,
    configured: Option<Placement>,
    done: bool,
}

impl Popup {
    /// Parent must already be mapped, its window-local coordinates known, and no
    /// existing popup from this transport may be above the new popup. All globals,
    /// parent and optional seat must belong to this queue's connection. A non-grabbing
    /// popup does not acquire focus: caller must implement dismissal and only offer
    /// interactions possible without focus (e.g. pointer-only or inert tooltip).
    /// WM base Ping/Pong belongs to the owner of the global.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create<D>(
        compositor: &wl_compositor::WlCompositor,
        wm_base: &xdg_wm_base::XdgWmBase,
        bar_layer: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        viewporter: Option<&wp_viewporter::WpViewporter>,
        qh: &QueueHandle<D>,
        id: PopupId,
        anchor: AnchorRect,
        size: LogicalSize,
        grab: Option<Grab<'_>>,
    ) -> Result<Self, PopupError>
    where
        D: Dispatch<wl_surface::WlSurface, PopupId>
            + Dispatch<xdg_surface::XdgSurface, PopupId>
            + Dispatch<xdg_popup::XdgPopup, PopupId>
            + Dispatch<xdg_positioner::XdgPositioner, ()>
            + Dispatch<wp_viewport::WpViewport, PopupId>
            + 'static,
    {
        if anchor.x < 0
            || anchor.y < 0
            || anchor.width <= 0
            || anchor.height <= 0
            || anchor.x.checked_add(anchor.width).is_none()
            || anchor.y.checked_add(anchor.height).is_none()
        {
            return Err(PopupError::InvalidAnchor);
        }
        if size.width <= 0 || size.height <= 0 {
            return Err(PopupError::InvalidSize);
        }
        if !compositor.is_alive()
            || !wm_base.is_alive()
            || !bar_layer.is_alive()
            || viewporter.is_some_and(|v| !v.is_alive())
            || grab.as_ref().is_some_and(|g| !g.seat.is_alive())
        {
            return Err(PopupError::DeadProxy);
        }

        let positioner = wm_base.create_positioner(qh, ());
        positioner.set_size(size.width, size.height);
        positioner.set_anchor_rect(anchor.x, anchor.y, anchor.width, anchor.height);
        positioner.set_anchor(xdg_positioner::Anchor::Top);
        positioner.set_gravity(xdg_positioner::Gravity::Top);
        positioner.set_offset(0, -6); // Stock Classic root menu gap.
        positioner.set_constraint_adjustment(
            xdg_positioner::ConstraintAdjustment::SlideX
                | xdg_positioner::ConstraintAdjustment::FlipX
                | xdg_positioner::ConstraintAdjustment::FlipY
                | xdg_positioner::ConstraintAdjustment::SlideY
                | xdg_positioner::ConstraintAdjustment::ResizeY,
        );

        let surface = compositor.create_surface(qh, id);
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, id);
        let role = xdg_surface.get_popup(None, &positioner, qh, id);
        bar_layer.get_popup(&role);
        if let Some(grab) = grab {
            role.grab(grab.seat, grab.serial.get());
        }
        positioner.destroy();
        let viewport = viewporter.map(|global| global.get_viewport(&surface, qh, id));
        surface.commit();

        Ok(Self {
            surface,
            xdg_surface,
            role,
            viewport,
            pending: None,
            configured: None,
            done: false,
        })
    }

    /// Cache role state from xdg_popup.configure; only xdg_surface.configure completes it.
    pub(crate) fn on_popup_configure(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<(), PopupError> {
        if self.done {
            return Ok(());
        }
        if width <= 0 || height <= 0 {
            return Err(PopupError::InvalidConfigure);
        }
        self.pending = Some(Placement {
            x,
            y,
            size: LogicalSize { width, height },
        });
        Ok(())
    }

    /// ACK a complete configure and return logical geometry to paint with. Caller
    /// configures destination and damages/attaches/commits actual pixels separately.
    pub(crate) fn on_surface_configure(
        &mut self,
        serial: u32,
    ) -> Result<Option<Placement>, PopupError> {
        if self.done {
            return Ok(None);
        }
        let placement = self
            .pending
            .take()
            .or(self.configured)
            .ok_or(PopupError::MissingPlacement)?;
        self.xdg_surface.ack_configure(serial);
        self.configured = Some(placement);
        Ok(Some(placement))
    }

    /// Call immediately before attaching a buffer to commit. A viewport uses a
    /// buffer scale of 1; the caller sets integer scale itself without a viewport.
    pub(crate) fn prepare_viewport(&self) -> Option<LogicalSize> {
        let placement = self.configured.filter(|_| !self.done)?;
        if let Some(viewport) = &self.viewport {
            self.surface.set_buffer_scale(1);
            viewport.set_destination(placement.size.width, placement.size.height);
        }
        Some(placement.size)
    }

    /// Mark xdg_popup.popup_done terminal. Caller clears hit state and drops Popup
    /// after dispatch; it must not paint or re-map this role.
    pub(crate) fn on_done(&mut self) {
        self.done = true;
        self.pending = None;
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        if self.role.is_alive() {
            self.role.destroy();
        }
        if self.xdg_surface.is_alive() {
            self.xdg_surface.destroy();
        }
        if let Some(viewport) = &self.viewport
            && viewport.is_alive()
        {
            viewport.destroy();
        }
        if self.surface.is_alive() {
            self.surface.destroy();
        }
    }
}
