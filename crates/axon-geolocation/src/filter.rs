//! Clash TUN 反 IP 漂移与定位精度过滤器。

use crate::{GeoCoordinates, GeoPositionSource, MAX_ACCURACY_METERS};

/// 反 IP 漂移与合法性过滤结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationFilterRejection {
    /// 经纬度或精度包含 NaN/Inf 或超出地球坐标范围。
    InvalidCoordinates,
    /// 来源为公网 IP 反查（Clash TUN 下必漂移至代理节点）。
    IpSourceBlocked,
    /// 定位误差半径超出街区级上限，视为粗定位或回落 IP 定位。
    AccuracyTooLow {
        /// 实测误差半径（米，向上取整展示）。
        accuracy_meters: u64,
        /// 允许的最大误差半径（米）。
        limit_meters: u64,
    },
}

impl LocationFilterRejection {
    /// 面向日志与界面诊断的中文原因说明。
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::InvalidCoordinates => "定位坐标无效或超出合法经纬度范围".to_owned(),
            Self::IpSourceBlocked => "已拦截基于 IP 的定位结果，避免代理漂移".to_owned(),
            Self::AccuracyTooLow {
                accuracy_meters,
                limit_meters,
            } => format!(
                "定位误差半径过大（约 {accuracy_meters} 米，超过 {limit_meters} 米上限），已忽略"
            ),
        }
    }
}

/// 使用内置上限 [`MAX_ACCURACY_METERS`] 校验并过滤采集到的坐标。
pub fn filter_coordinates(
    coords: GeoCoordinates,
) -> Result<GeoCoordinates, LocationFilterRejection> {
    filter_coordinates_with_limit(coords, MAX_ACCURACY_METERS)
}

/// 校验坐标范围，并拦截 IP 来源与低精度结果。
pub fn filter_coordinates_with_limit(
    coords: GeoCoordinates,
    max_accuracy_meters: f64,
) -> Result<GeoCoordinates, LocationFilterRejection> {
    if !coords.latitude.is_finite()
        || !coords.longitude.is_finite()
        || !coords.accuracy_meters.is_finite()
        || !(-90.0..=90.0).contains(&coords.latitude)
        || !(-180.0..=180.0).contains(&coords.longitude)
        || coords.accuracy_meters < 0.0
    {
        return Err(LocationFilterRejection::InvalidCoordinates);
    }
    if coords.source == GeoPositionSource::IpAddress {
        return Err(LocationFilterRejection::IpSourceBlocked);
    }
    if coords.accuracy_meters > max_accuracy_meters {
        return Err(LocationFilterRejection::AccuracyTooLow {
            accuracy_meters: coords.accuracy_meters.ceil() as u64,
            limit_meters: max_accuracy_meters.round() as u64,
        });
    }
    Ok(coords)
}

#[cfg(test)]
mod tests {
    use super::{LocationFilterRejection, filter_coordinates};
    use crate::{GeoCoordinates, GeoPositionSource};

    fn sample(source: GeoPositionSource, accuracy_meters: f64) -> GeoCoordinates {
        GeoCoordinates {
            latitude: 31.2397,
            longitude: 121.4998,
            accuracy_meters,
            source,
            captured_at_ms: 1_796_711_700_000,
        }
    }

    #[test]
    fn ip_source_is_always_rejected_even_with_small_accuracy() {
        let result = filter_coordinates(sample(GeoPositionSource::IpAddress, 50.0));
        assert_eq!(result, Err(LocationFilterRejection::IpSourceBlocked));
    }

    #[test]
    fn coarse_accuracy_beyond_500m_is_rejected() {
        let result = filter_coordinates(sample(GeoPositionSource::Wifi, 1_200.0));
        assert_eq!(
            result,
            Err(LocationFilterRejection::AccuracyTooLow {
                accuracy_meters: 1_200,
                limit_meters: 500,
            })
        );
    }

    #[test]
    fn valid_wifi_and_satellite_coordinates_pass_filter() {
        let wifi = sample(GeoPositionSource::Wifi, 35.0);
        assert_eq!(filter_coordinates(wifi), Ok(wifi));
        let gps = sample(GeoPositionSource::Satellite, 8.0);
        assert_eq!(filter_coordinates(gps), Ok(gps));
    }

    #[test]
    fn nan_or_out_of_range_coordinates_are_rejected() {
        let mut bad = sample(GeoPositionSource::Wifi, 20.0);
        bad.latitude = 95.0;
        assert_eq!(
            filter_coordinates(bad),
            Err(LocationFilterRejection::InvalidCoordinates)
        );
        bad.latitude = f64::NAN;
        assert_eq!(
            filter_coordinates(bad),
            Err(LocationFilterRejection::InvalidCoordinates)
        );
    }
}
