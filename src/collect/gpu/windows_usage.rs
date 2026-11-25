// Added for rztop on 2026-11-25: sample Windows engine utilization by adapter.
use crate::collect::win::{PdhCounter, PdhQuery};
use std::collections::HashMap;
use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTERADDRESS, D3DKMT_ADAPTERINFO, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS2,
    D3DKMT_QUERYADAPTERINFO, D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo,
    KMTQAITYPE_ADAPTERADDRESS,
};

type Luid = (u32, u32);
pub(super) type PciAddress = (u32, u32, u32);

/// Resolve vendor PCI addresses to the LUIDs used in Windows GPU Engine counters.
pub(super) fn adapter_ids() -> Vec<(PciAddress, Luid)> {
    let mut request = D3DKMT_ENUMADAPTERS2::default();
    // SAFETY: a null array requests the supported count. The second call receives
    // a live array of that capacity. Each returned handle is closed below.
    unsafe {
        if D3DKMTEnumAdapters2(&mut request).0 != 0 || request.NumAdapters == 0 {
            return Vec::new();
        }
        let mut adapters = vec![D3DKMT_ADAPTERINFO::default(); request.NumAdapters as usize];
        request.pAdapters = adapters.as_mut_ptr();
        if D3DKMTEnumAdapters2(&mut request).0 != 0 {
            return Vec::new();
        }
        adapters.truncate(request.NumAdapters as usize);
        adapters
            .into_iter()
            .filter_map(|adapter| {
                let mut address = D3DKMT_ADAPTERADDRESS::default();
                let mut query = D3DKMT_QUERYADAPTERINFO {
                    hAdapter: adapter.hAdapter,
                    Type: KMTQAITYPE_ADAPTERADDRESS,
                    pPrivateDriverData: (&mut address as *mut D3DKMT_ADAPTERADDRESS).cast(),
                    PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTERADDRESS>() as u32,
                };
                let status = D3DKMTQueryAdapterInfo(&mut query);
                let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                    hAdapter: adapter.hAdapter,
                });
                (status.0 == 0).then_some((
                    (
                        address.BusNumber,
                        address.DeviceNumber,
                        address.FunctionNumber,
                    ),
                    (
                        adapter.AdapterLuid.HighPart as u32,
                        adapter.AdapterLuid.LowPart,
                    ),
                ))
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) struct EngineUsage {
    counters: Option<(PdhQuery, PdhCounter)>,
}

impl EngineUsage {
    pub(super) fn sample(&mut self) -> HashMap<Luid, i64> {
        if self.counters.is_none() {
            self.counters = (|| {
                let query = PdhQuery::open().ok()?;
                let counter = query.add_english(r"\GPU Engine(*)\Utilization Percentage")?;
                Some((query, counter))
            })();
        }
        let Some((query, counter)) = &self.counters else {
            return HashMap::new();
        };
        if query.collect().is_err() {
            self.counters = None;
            return HashMap::new();
        }
        counter.array().map(busiest_engines).unwrap_or_default()
    }
}

fn engine_id(name: &str) -> Option<(Luid, u32, u32)> {
    let (process, engine) = name.strip_prefix("pid_")?.split_once("_luid_")?;
    process.parse::<u32>().ok()?;
    let (luid, engine) = engine.split_once("_phys_")?;
    let (high, low) = luid.split_once('_')?;
    let hex = |part: &str| u32::from_str_radix(part.strip_prefix("0x")?, 16).ok();
    let (physical, node) = engine.split_once("_eng_")?;
    let node = node.split('_').next()?;
    Some((
        (hex(high)?, hex(low)?),
        physical.parse().ok()?,
        node.parse().ok()?,
    ))
}

fn busiest_engines(samples: Vec<(String, f64)>) -> HashMap<Luid, i64> {
    let mut engines = HashMap::<_, f64>::new();
    for (name, value) in samples {
        if value.is_finite()
            && value >= 0.0
            && let Some(engine) = engine_id(&name)
        {
            // Multiple processes can share an engine. Independent engines can run in parallel.
            *engines.entry(engine).or_default() += value;
        }
    }
    let mut adapters = HashMap::<_, i64>::new();
    for ((luid, _, _), usage) in engines {
        let busiest = adapters.entry(luid).or_default();
        *busiest = (*busiest).max(usage.min(100.0).round() as i64);
    }
    adapters
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_sum_processes_on_each_engine_and_keep_adapters_separate() {
        let readings = [
            (
                "pid_4_luid_0x00000000_0x00009a0f_phys_0_eng_0_engtype_3d",
                13.0,
            ),
            (
                "pid_5_luid_0x00000000_0x00009a0f_phys_0_eng_0_engtype_3d",
                27.0,
            ),
            (
                "pid_5_luid_0x00000000_0x00009a0f_phys_0_eng_1_engtype_copy",
                30.0,
            ),
            (
                "pid_5_luid_0x00000000_0x00009a0f_phys_1_eng_0_engtype_3d",
                22.0,
            ),
            (
                "pid_5_luid_0x00000000_0x0000bb94_phys_0_eng_0_engtype_3d",
                77.0,
            ),
            ("_Total", 100.0),
        ];
        let usage = busiest_engines(readings.into_iter().map(|(n, v)| (n.into(), v)).collect());
        assert_eq!(usage, HashMap::from([((0, 0x9a0f), 40), ((0, 0xbb94), 77)]));
    }
}
