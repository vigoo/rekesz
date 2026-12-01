mod cache;

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use gpui::RenderImage;
use image::{DynamicImage, Frame};

use crate::rendering::pipeline::RenderPipeline as CoreRenderPipeline;
use crate::rendering::{RenderIdentity, RenderVariant};

use crate::rendering::pipeline::RenderInvocation;
use crate::scheduler::{ResourceBroker, TaskPriority};
pub use cache::{DecodedPreview, PreviewCache, PreviewCacheStats, PreviewState};

/// UI adapter around the renderer. Core execution returns a renderer-owned
/// image; this layer performs the GPUI conversion and exposes preview state.
#[derive(Clone)]
pub struct PreviewRenderer {
    pub pipeline: CoreRenderPipeline,
}

impl PreviewRenderer {
    pub fn with_broker(
        cache_root: PathBuf,
        broker: ResourceBroker,
        source_cache_capacity: usize,
    ) -> Self {
        Self {
            pipeline: CoreRenderPipeline::with_broker(cache_root, broker, source_cache_capacity),
        }
    }

    pub fn with_source_cache_capacity(
        cache_root: PathBuf,
        parallelism: usize,
        raw_parallelism: usize,
        source_cache_capacity: usize,
    ) -> Self {
        Self {
            pipeline: CoreRenderPipeline::with_source_cache_capacity(
                cache_root,
                parallelism,
                raw_parallelism,
                source_cache_capacity,
            ),
        }
    }

    pub fn broker(&self) -> &ResourceBroker {
        self.pipeline.broker()
    }

    pub fn stats(&self) -> crate::rendering::pipeline::PipelineStats {
        self.pipeline.stats()
    }

    pub fn cache_writer_snapshot(&self) -> crate::rendering::pipeline::CacheWriterSnapshot {
        self.pipeline.cache_writer_snapshot()
    }

    pub fn has_disk_cache(
        &self,
        path: &std::path::Path,
        variant: RenderVariant,
        render_identity: RenderIdentity,
    ) -> bool {
        self.pipeline.has_disk_cache(path, variant, render_identity)
    }

    pub fn disk_cache_usage(&self) -> Result<crate::rendering::pipeline::DiskCacheUsage, String> {
        self.pipeline.disk_cache_usage()
    }

    pub fn clear_disk_cache(&self) -> Result<(), String> {
        self.pipeline.clear_disk_cache()
    }

    pub fn set_source_cache_capacity(&self, capacity: usize) {
        self.pipeline.set_source_cache_capacity(capacity);
    }

    pub fn render(
        &self,
        path: PathBuf,
        variant: RenderVariant,
        interactive: bool,
        durable_cache_write: bool,
        cancelled: &Arc<AtomicBool>,
    ) -> PreviewState {
        self.render_with_recipe(
            RenderInvocation {
                path,
                variant,
                render_identity: RenderIdentity::default(),
                recipe: None,
                priority: TaskPriority::from_interactive(interactive),
                durable_cache_write,
            },
            cancelled,
        )
    }

    pub fn render_with_recipe(
        &self,
        invocation: RenderInvocation<'_>,
        cancelled: &Arc<AtomicBool>,
    ) -> PreviewState {
        self.render_with_recipe_promotable(invocation, None, cancelled)
    }

    pub fn render_with_recipe_promotable(
        &self,
        invocation: RenderInvocation<'_>,
        promotion: Option<&crate::scheduler::PromotionCell>,
        cancelled: &Arc<AtomicBool>,
    ) -> PreviewState {
        match self
            .pipeline
            .render_with_recipe_promotable(invocation, promotion, cancelled)
        {
            Ok(rendered) => match Arc::try_unwrap(rendered) {
                Ok(owned) => {
                    let image = Arc::new(render_image_owned(owned.image));
                    PreviewState::Loaded(Arc::new(DecodedPreview {
                        image,
                        metadata: owned.metadata,
                    }))
                }
                Err(shared) => {
                    let image = Arc::new(render_image(&shared.image));
                    PreviewState::Loaded(Arc::new(DecodedPreview {
                        image,
                        metadata: shared.metadata.clone(),
                    }))
                }
            },
            Err(error) => PreviewState::Error(error),
        }
    }
}

pub fn render_image(decoded: &DynamicImage) -> RenderImage {
    let mut buffer = decoded.to_rgba8();
    for pixel in buffer.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    RenderImage::new(smallvec::smallvec![Frame::new(buffer)])
}

fn render_image_owned(decoded: DynamicImage) -> RenderImage {
    let mut buffer = decoded.into_rgba8();
    for pixel in buffer.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    RenderImage::new(smallvec::smallvec![Frame::new(buffer)])
}

#[cfg(test)]
mod tests;
