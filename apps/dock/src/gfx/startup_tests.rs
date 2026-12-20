//! Device-contract regression, without opening windows or taking over the shell.
use super::*;
use windows::Win32::{
    Graphics::{Direct2D::ID2D1Multithread, Direct3D11::D3D11_CREATE_DEVICE_SINGLETHREADED},
    System::WinRT::{
        CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT,
        DispatcherQueueOptions,
    },
};

#[test]
fn composition_device_keeps_native_thread_protection_and_survives_repeated_startup() -> Result<()> {
    let _queue = unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        })?
    };
    for _ in 0..8 {
        let gfx = Gfx::new()?;
        assert_eq!(
            unsafe { gfx.d3d.GetCreationFlags() } & D3D11_CREATE_DEVICE_SINGLETHREADED.0,
            0,
            "the device handed to the compositor must retain D3D threading safety"
        );
        let threading: ID2D1Multithread = unsafe { gfx._d2d.GetFactory()? }.cast()?;
        assert!(
            unsafe { threading.GetMultithreadProtected() }.as_bool(),
            "D2D must inherit the thread-safe DXGI device's factory mode"
        );
        for _ in 0..24 {
            let brush = gfx.draw(16, 16, |dc| {
                unsafe {
                    dc.Clear(Some(&TRANSPARENT));
                }
                Ok(())
            })?;
            let visual = gfx.compositor.CreateSpriteVisual()?;
            visual.SetBrush(&brush)?;
        }
        gfx.flush_released_drawings()?;
        gfx.check_device()?;
    }
    Ok(())
}
