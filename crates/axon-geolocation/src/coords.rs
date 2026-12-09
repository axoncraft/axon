//! 坐标纠偏（WGS-84 -> GCJ-02）、Haversine 距离与空间网格键计算。

use std::f64::consts::PI;

const EARTH_RADIUS_METERS: f64 = 6_371_000.0;
const KRASOVSKY_A: f64 = 6_378_245.0;
const KRASOVSKY_EE: f64 = 0.006_693_421_622_965_943;

/// 判断 WGS-84 坐标是否大致位于中国大陆及港澳台纠偏区域内。
///
/// 境外坐标不做 GCJ-02 偏移，避免海外旅行或测试时引入人为误差。
#[must_use]
pub fn is_in_china_mainland(lat: f64, lng: f64) -> bool {
    (0.8293..=55.8271).contains(&lat) && (72.004..=137.8347).contains(&lng)
}

/// 将 WGS-84（OS/GPS 原生坐标）转换为 GCJ-02（高德/腾讯坐标系）。
///
/// 仅在境内范围执行标准椭圆偏心率转换；境外原样透传。
#[must_use]
pub fn wgs84_to_gcj02(lat: f64, lng: f64) -> (f64, f64) {
    if !lat.is_finite() || !lng.is_finite() || !is_in_china_mainland(lat, lng) {
        return (lat, lng);
    }
    let mut d_lat = transform_lat(lng - 105.0, lat - 35.0);
    let mut d_lng = transform_lng(lng - 105.0, lat - 35.0);
    let rad_lat = (lat / 180.0) * PI;
    let mut magic = rad_lat.sin();
    magic = 1.0 - KRASOVSKY_EE * magic * magic;
    let sqrt_magic = magic.sqrt();
    d_lat = (d_lat * 180.0) / ((KRASOVSKY_A * (1.0 - KRASOVSKY_EE)) / (magic * sqrt_magic) * PI);
    d_lng = (d_lng * 180.0) / (KRASOVSKY_A / sqrt_magic * rad_lat.cos() * PI);
    (lat + d_lat, lng + d_lng)
}

fn transform_lat(x: f64, y: f64) -> f64 {
    let mut ret = -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * 2.0 / 3.0;
    ret += (20.0 * (y * PI).sin() + 40.0 * (y / 3.0 * PI).sin()) * 2.0 / 3.0;
    ret += (160.0 * (y / 12.0 * PI).sin() + 320.0 * (y * PI / 30.0).sin()) * 2.0 / 3.0;
    ret
}

fn transform_lng(x: f64, y: f64) -> f64 {
    let mut ret = 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * 2.0 / 3.0;
    ret += (20.0 * (x * PI).sin() + 40.0 * (x / 3.0 * PI).sin()) * 2.0 / 3.0;
    ret += (150.0 * (x / 12.0 * PI).sin() + 300.0 * (x / 30.0 * PI).sin()) * 2.0 / 3.0;
    ret
}

/// 计算两个 WGS-84 坐标点之间的球面距离（米）。
#[must_use]
pub fn haversine_distance_meters(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> f64 {
    if !lat1.is_finite() || !lng1.is_finite() || !lat2.is_finite() || !lng2.is_finite() {
        return f64::INFINITY;
    }
    let d_lat = (lat2 - lat1).to_radians();
    let d_lng = (lng2 - lng1).to_radians();
    let r_lat1 = lat1.to_radians();
    let r_lat2 = lat2.to_radians();
    let a = (d_lat / 2.0).sin().powi(2) + r_lat1.cos() * r_lat2.cos() * (d_lng / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    EARTH_RADIUS_METERS * c
}

/// 将经纬度量化为约 100 米级的空间网格键，供 Daemon L2 缓存共享命中。
#[must_use]
pub fn grid_key(lat: f64, lng: f64) -> (i64, i64) {
    let lat_bucket = (lat * 1_000.0).round() as i64;
    let lng_bucket = (lng * 1_000.0).round() as i64;
    (lat_bucket, lng_bucket)
}

#[cfg(test)]
mod tests {
    use super::{grid_key, haversine_distance_meters, is_in_china_mainland, wgs84_to_gcj02};

    #[test]
    fn domestic_wgs84_applies_gcj02_offset_and_foreign_stays_unchanged() {
        let (lat, lng) = (31.2397_f64, 121.4998_f64);
        assert!(is_in_china_mainland(lat, lng));
        let (g_lat, g_lng) = wgs84_to_gcj02(lat, lng);
        // 上海陆家嘴 WGS-84 到 GCJ-02 存在约几百米东北向偏移
        assert!((g_lat - lat).abs() > 0.0005);
        assert!((g_lng - lng).abs() > 0.001);

        let tokyo = (35.6762_f64, 139.6503_f64);
        assert!(!is_in_china_mainland(tokyo.0, tokyo.1));
        assert_eq!(wgs84_to_gcj02(tokyo.0, tokyo.1), tokyo);
    }

    #[test]
    fn haversine_matches_expected_street_distance() {
        let same = haversine_distance_meters(31.2397, 121.4998, 31.2397, 121.4998);
        assert!(same < 0.01);
        // 纬度相差 0.001 度约 111 米
        let nearby = haversine_distance_meters(31.2397, 121.4998, 31.2407, 121.4998);
        assert!((105.0..=118.0).contains(&nearby), "实际距离: {nearby}");
    }

    #[test]
    fn grid_key_buckets_nearby_points_into_same_cell() {
        assert_eq!(grid_key(31.23971, 121.49981), grid_key(31.23999, 121.49961));
        assert_ne!(grid_key(31.2397, 121.4998), grid_key(31.2420, 121.4998));
    }
}
