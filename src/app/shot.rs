//! Self-test hook: pictures of Rec's own windows without a screen to look
//! at. REC_GUI_SHOT=DIR draws every open window into DIR/NAME.ppm after
//! REC_GUI_SHOT_AT seconds (4), REC_GUI_SHOT_HEIGHT points tall if set, so a
//! long sidebar fits. It works while the screen is locked.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::{Gpu, Win};

pub struct Shot {
    pub dir: PathBuf,
    pub at: f64,
    height: Option<f32>,
}

impl Shot {
    pub fn from_env() -> Option<Shot> {
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok());
        Some(Shot {
            dir: std::env::var_os("REC_GUI_SHOT")?.into(),
            at: num("REC_GUI_SHOT_AT").unwrap_or(4.0),
            height: num("REC_GUI_SHOT_HEIGHT").map(|h| h as f32),
        })
    }

    /// Draw `win` with `ui` into DIR/NAME.ppm.
    pub fn take(&self, gpu: &Gpu, win: &mut Win, name: &str, mut ui: impl FnMut(&mut egui::Ui)) {
        let size = win.window.inner_size().to_logical::<f32>(win.window.scale_factor());
        let (w, h) = (size.width.max(100.0), self.height.unwrap_or(size.height).max(100.0));
        const PPP: f32 = 2.0;
        let px = [(w * PPP) as u32, (h * PPP) as u32];
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shot"),
            size: wgpu::Extent3d { width: px[0], height: px[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: win.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        // Layouts that measure themselves settle after a few frames.
        for _ in 0..4 {
            let mut input = win.egui.take_egui_input(&win.window);
            input.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h)));
            if let Some(v) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
                v.native_pixels_per_point = Some(PPP);
            }
            let out = win.ctx.run_ui(input, &mut ui);
            let prims = win.ctx.tessellate(out.shapes, out.pixels_per_point);
            super::draw(gpu, win, &texture.create_view(&Default::default()), px, out.pixels_per_point, &prims, &out.textures_delta);
        }
        if let Err(e) = self.save(gpu, &texture, px, win.config.format, &self.dir.join(format!("{name}.ppm"))) {
            eprintln!("rec: shot: {e:#}");
        }
    }

    fn save(&self, gpu: &Gpu, texture: &wgpu::Texture, [w, h]: [u32; 2], format: wgpu::TextureFormat, path: &Path) -> anyhow::Result<()> {
        let stride = (w * 4).next_multiple_of(256);
        let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shot"),
            size: (stride * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
            },
            texture.size(),
        );
        gpu.queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        gpu.device.poll(wgpu::PollType::wait_indefinitely())?;
        let data = buf.slice(..).get_mapped_range()?;
        let bgra = matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        std::fs::create_dir_all(&self.dir)?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        write!(f, "P6 {w} {h} 255\n")?;
        for row in data.chunks(stride as usize) {
            for p in row[..w as usize * 4].chunks(4) {
                f.write_all(&if bgra { [p[2], p[1], p[0]] } else { [p[0], p[1], p[2]] })?;
            }
        }
        Ok(())
    }
}
