//! Exercise Metal through the list and queue methods exposed to callers.

use std::ffi::c_void;
use std::ptr::{from_ref, null, null_mut};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use super::super::{ALLOCATOR_IIDS, Barrier, CopyLocation, LIST_IIDS, Rect};
use crate::metal::{Metal, metal, on};
use crate::object::{HRESULT, S_OK, This, guid, release_ref, slot};
use crate::resource::PlacedFootprint;

const SIDE: u32 = 64;
const PITCH: u32 = SIDE * 4;
const IMAGE_BYTES: usize = (SIDE * PITCH) as usize;
const RGBA8: u32 = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;
const RED: [f32; 4] = [1., 0., 0., 1.];
const GREEN: [f32; 4] = [0., 1., 0., 1.];
const RED_BYTES: [u8; 4] = [255, 0, 0, 255];

fn create(f: impl FnOnce(*mut This) -> HRESULT) -> This {
    let mut object = null();
    assert_eq!(f(&mut object), S_OK);
    assert!(!object.is_null());
    object
}

fn iid<T: Interface>() -> crate::object::Iid {
    let id = T::IID;
    guid(id.data1, id.data2, id.data3, id.data4)
}

struct QueueFixture {
    metal: &'static Metal,
    queue: This,
    fence: This,
    signal_slot: usize,
    fence_value: u64,
    allocator: This,
    rtv_start: u64,
    rtv_stride: u64,
    objects: Vec<This>,
    in_flight: bool,
}

impl QueueFixture {
    fn new(name: &str, targets: u32) -> Option<Self> {
        let Some(metal) = on().then(metal).flatten() else {
            println!("SKIPPED {name}: native Metal bridge unavailable");
            return None;
        };
        // The descriptor heap API reads an optional console placement tail.
        #[repr(C)]
        struct RtvHeap {
            desc: D3D12_DESCRIPTOR_HEAP_DESC,
            placement: [u64; 2],
        }
        let desc = RtvHeap {
            desc: D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: targets,
                ..Default::default()
            },
            placement: [0; 2],
        };
        let heap = create(|out| {
            crate::descriptor::create_heap(
                null(),
                from_ref(&desc).cast(),
                &iid::<ID3D12DescriptorHeap>(),
                out,
            )
        });
        let queue = crate::queue::test_queue();
        let signal_slot = if crate::device::newer() { 0x80 } else { 0x70 };
        let fence =
            create(|out| crate::fence::create(null(), 0, 0, &crate::fence::FENCE_IIDS[0], out));
        let allocator =
            create(|out| super::super::create_allocator(null(), 0, &ALLOCATOR_IIDS[0], out));
        Some(Self {
            metal,
            queue,
            fence,
            signal_slot,
            fence_value: 0,
            allocator,
            rtv_start: slot::<extern "system" fn(This) -> u64>(heap, 0x48)(heap),
            rtv_stride: u64::from(crate::descriptor::increment_size(
                null(),
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV.0 as u32,
            )),
            objects: vec![heap, queue, fence, allocator],
            in_flight: false,
        })
    }

    fn resource(
        &mut self,
        desc: D3D12_RESOURCE_DESC,
        kind: D3D12_HEAP_TYPE,
        state: D3D12_RESOURCE_STATES,
    ) -> This {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: kind,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let resource = create(|out| {
            crate::resource::create_committed(
                null(),
                from_ref(&heap).cast(),
                0,
                from_ref(&desc).cast(),
                state.0 as u32,
                null(),
                &iid::<ID3D12Resource>(),
                out,
            )
        });
        self.objects.push(resource);
        resource
    }

    fn target(&mut self, index: u32, samples: u32) -> This {
        let resource = self.resource(
            D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(SIDE),
                Height: SIDE,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: samples,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            },
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        );
        crate::descriptor::create_rtv(null(), resource, null(), self.rtv(index));
        resource
    }

    fn readback(&mut self, images: usize) -> This {
        self.resource(
            D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (images * IMAGE_BYTES) as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
    }

    fn list(&mut self) -> This {
        let list = create(|out| {
            super::super::create_list(null(), 0, 0, self.allocator, null(), &LIST_IIDS[0], out)
        });
        self.objects.push(list);
        list
    }

    fn rtv(&self, index: u32) -> u64 {
        self.rtv_start + u64::from(index) * self.rtv_stride
    }

    fn clear(&self, list: This, index: u32, color: [f32; 4]) {
        slot::<extern "system" fn(This, u64, *const [f32; 4], u32, *const Rect)>(list, 52 * 8)(
            list,
            self.rtv(index),
            &color,
            0,
            null(),
        );
    }

    fn submit(&mut self, list: This, label: &str) {
        let errors = self.metal.errors();
        let queue = self.queue;
        let fence = self.fence;
        self.fence_value += 1;
        let value = self.fence_value;
        assert_eq!(
            slot::<extern "system" fn(This) -> HRESULT>(list, 9 * 8)(list),
            S_OK
        );
        self.in_flight = true;
        slot::<extern "system" fn(This, u32, *const This)>(queue, 0x50)(queue, 1, &list);
        let signal =
            slot::<extern "system" fn(This, This, u64) -> HRESULT>(queue, self.signal_slot);
        assert_eq!(signal(queue, fence, value), S_OK);
        let completed = slot::<extern "system" fn(This) -> u64>(fence, 0x40);
        let deadline = Instant::now() + Duration::from_secs(5);
        while completed(fence) < value {
            assert!(
                Instant::now() < deadline,
                "{label}: queue fence did not complete"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        self.in_flight = false;
        assert_eq!(
            self.metal.errors(),
            errors,
            "{label}: GPU command buffer failed"
        );
    }
}

impl Drop for QueueFixture {
    fn drop(&mut self) {
        // A timeout is a test failure. Do not free memory the GPU may still use.
        if !self.in_flight {
            for object in self.objects.drain(..).rev() {
                release_ref(object);
            }
        }
    }
}

fn transition(
    list: This,
    resource: This,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let barrier = Barrier {
        kind: 0,
        flags: 0,
        first: resource,
        second: (u64::from(before.0 as u32) << 32)
            | u64::from(D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        last: u64::from(after.0 as u32),
    };
    slot::<extern "system" fn(This, u32, *const Barrier) -> u32>(list, 26 * 8)(list, 1, &barrier);
}

fn copy_to_readback(list: This, source: This, readback: This, image: usize) {
    let src = CopyLocation::whole(source);
    let footprint = PlacedFootprint::new((image * IMAGE_BYTES) as u64, RGBA8, SIDE, SIDE, PITCH);
    let dst = CopyLocation::placed(readback, footprint);
    let copy = slot::<
        extern "system" fn(
            This,
            *const CopyLocation,
            u32,
            u32,
            u32,
            *const CopyLocation,
            *const [u32; 6],
        ),
    >(list, 16 * 8);
    copy(list, &dst, 0, 0, 0, &src, null());
}

fn first_wrong_pixel(readback: This, image: usize, expected: [u8; 4]) -> Option<(usize, [u8; 4])> {
    let (_, bytes) = crate::resource::buffer_bytes(readback).expect("readback buffer");
    assert!((image as u64) < bytes / IMAGE_BYTES as u64);
    let mut data = null_mut();
    let map = slot::<extern "system" fn(This, u32, *const c_void, *mut *mut u8) -> HRESULT>(
        readback, 0x40,
    );
    assert_eq!(map(readback, 0, null(), &mut data), S_OK);
    assert!(!data.is_null());
    // SAFETY: the fixture allocates a slot of IMAGE_BYTES for each image and
    // waits for the fence before mapping.
    let pixels = unsafe { std::slice::from_raw_parts(data.add(image * IMAGE_BYTES), IMAGE_BYTES) };
    let (pixels, remainder) = pixels.as_chunks::<4>();
    assert!(remainder.is_empty(), "incomplete RGBA8 pixel");
    let wrong = pixels
        .iter()
        .enumerate()
        .find_map(|(i, &pixel)| (pixel != expected).then_some((i, pixel)));
    slot::<extern "system" fn(This, u32, *const c_void)>(readback, 0x48)(readback, 0, null());
    wrong
}

#[test]
fn deferred_msaa_clear_completes_on_queue() {
    let Some(mut f) = QueueFixture::new("deferred_msaa_clear_completes_on_queue", 2) else {
        return;
    };
    let single = f.target(0, 1);
    let multisample = f.target(1, 4);
    let readback = f.readback(1);

    let control = f.list();
    f.clear(control, 0, RED);
    transition(
        control,
        single,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    copy_to_readback(control, single, readback, 0);
    f.submit(control, "single-sample clear/copy");
    assert_eq!(first_wrong_pixel(readback, 0, RED_BYTES), None);
    println!("single-sample clear/copy control: all pixels red");

    let list = f.list();
    f.clear(list, 1, GREEN);
    transition(
        list,
        multisample,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
    );
    // Do not issue a resolve: this isolates the deferred MSAA clear itself.
    f.submit(list, "standalone MSAA clear");
    println!("standalone MSAA clear: no GPU command-buffer errors");
}

#[test]
fn color_msaa_resolve_uses_normal_queue() {
    let Some(mut f) = QueueFixture::new("color_msaa_resolve_uses_normal_queue", 3) else {
        return;
    };
    let source = f.target(0, 4);
    let destinations = [f.target(1, 1), f.target(2, 1)];
    let readback = f.readback(5);
    let controls = [(RED, RED_BYTES), ([0., 0., 1., 1.], [0, 0, 255, 255])];
    let control = f.list();
    for (i, dst) in destinations.into_iter().enumerate() {
        f.clear(control, (i + 1) as u32, controls[i].0);
        transition(
            control,
            dst,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        copy_to_readback(control, dst, readback, i);
    }
    f.submit(control, "single-sample clear/copy controls");
    for (i, (_, expected)) in controls.into_iter().enumerate() {
        assert_eq!(
            first_wrong_pixel(readback, i, expected),
            None,
            "control {i}"
        );
        println!("clear/copy control {i}: all pixels {expected:?}");
    }

    let list = f.list();
    f.clear(list, 0, GREEN);
    transition(
        list,
        source,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
    );
    let resolve = slot::<extern "system" fn(This, This, u32, This, u32, u32)>(list, 19 * 8);
    let resolve_and_copy = |dst, subresource, image| {
        transition(
            list,
            dst,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_RESOLVE_DEST,
        );
        resolve(list, dst, subresource, source, 0, RGBA8);
        transition(
            list,
            dst,
            D3D12_RESOURCE_STATE_RESOLVE_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        copy_to_readback(list, dst, readback, image);
    };
    // The deliberately out-of-range destination subresource must not
    // modify subresource zero or emit a bad GPU command.
    resolve_and_copy(destinations[0], 1, 2);
    for (i, dst) in destinations.into_iter().enumerate() {
        resolve_and_copy(dst, 0, i + 3);
    }
    f.submit(list, "repeated color resolve");
    assert_eq!(
        first_wrong_pixel(readback, 2, RED_BYTES),
        None,
        "refused resolve modified destination"
    );
    println!("refused resolve: destination kept its red sentinel");

    let green = [0, 255, 0, 255];
    let wrong = [0, 1].map(|i| {
        let image = i + 3;
        let result = first_wrong_pixel(readback, image, green);
        if result.is_none() {
            println!("resolve {i}: all pixels green {green:?}");
        } else if first_wrong_pixel(readback, image, controls[i].1).is_none() {
            println!(
                "resolve {i}: destination kept its {:?} sentinel",
                controls[i].1
            );
        }
        result
    });
    assert_eq!(
        wrong, [None; 2],
        "resolved images must be green; mismatches are (index, RGBA)"
    );
}
