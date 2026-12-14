use super::*;
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Dxgi::Common::*;

// The video engine scales directly into a reusable 4:2:0 surface.
pub(super) struct Converter {
    copy: ID3D11DeviceContext,
    rgb: ID3D11Texture2D,
    context: ID3D11VideoContext1,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    output: ID3D11VideoProcessorOutputView,
    texture: ID3D11Texture2D,
}
impl Converter {
    pub(super) unsafe fn new(
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        fmt: avidclipper::Format,
    ) -> Result<Self> {
        let device: ID3D11VideoDevice = dev.cast()?;
        let context: ID3D11VideoContext1 = ctx.cast()?;
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let formats =
            device.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: width,
                InputHeight: height,
                InputFrameRate: rate,
                OutputWidth: fmt.width as _,
                OutputHeight: fmt.height as _,
                OutputFrameRate: rate,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            })?;
        let processor = device.CreateVideoProcessor(&formats, 0)?;
        context.VideoProcessorSetStreamFrameFormat(
            &processor,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        context.VideoProcessorSetStreamColorSpace1(
            &processor,
            0,
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        );
        context.VideoProcessorSetOutputColorSpace1(
            &processor,
            DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
        );
        let mut texture = None;
        dev.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: fmt.width as _,
                Height: fmt.height as _,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            },
            None,
            Some(&mut texture),
        )?;
        let texture = texture.unwrap();
        let mut output = None;
        device.CreateVideoProcessorOutputView(
            &texture,
            &formats,
            &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut output),
        )?;
        let mut rgb = None;
        dev.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            },
            None,
            Some(&mut rgb),
        )?;
        let rgb = rgb.unwrap();
        let mut input = None;
        device.CreateVideoProcessorInputView(
            &rgb,
            &formats,
            &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut input),
        )?;
        Ok(Self {
            copy: ctx.clone(),
            context,
            processor,
            input: input.unwrap(),
            rgb,
            output: output.unwrap(),
            texture,
        })
    }
    pub(super) unsafe fn convert(&self, src: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        self.copy.CopyResource(&self.rgb, src);
        let input = Some(self.input.clone());
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(input),
            ..Default::default()
        };
        let result = self.context.VideoProcessorBlt(
            &self.processor,
            &self.output,
            0,
            std::slice::from_ref(&stream),
        );
        ManuallyDrop::drop(&mut stream.pInputSurface);
        result?;
        Ok(self.texture.clone())
    }
}
