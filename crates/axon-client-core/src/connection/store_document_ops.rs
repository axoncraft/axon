//! 当前版本 `ClientStateDocument` 的档案自愈与登记操作。

use super::store::{
    ClientStateDocument, LOCAL_PROFILE_ID, LOCAL_PROFILE_LABEL, ONBOARDING_VERSION,
    ProfileProjection, ProfileSection,
};
use crate::connection::profile::{BackendProfile, EndpointSpec};

impl ClientStateDocument {
    /// 依据「零档案时的兼容路径」自愈出一份本机档案。
    ///
    /// 只有在**零档案**且后端配置文件存在时生效：这是老用户升级的第一条分支，
    /// 也是「回退读 `config.toml` 永久保留」的落点。命中后返回新档案 id。
    ///
    /// 自愈成功即视为「已过引导」：有 `config.toml` 的人是老用户（§8.4 的三分支），
    /// 不该被当成新用户推到四步引导里。
    pub fn ensure_local_profile(&mut self, backend_config_exists: bool) -> Option<String> {
        if let Some(id) = self.active_profile_id() {
            return Some(id);
        }
        if !backend_config_exists {
            return None;
        }
        self.profiles.insert(
            LOCAL_PROFILE_ID.to_owned(),
            ProfileSection {
                meta: BackendProfile::local(LOCAL_PROFILE_LABEL),
                projection: ProfileProjection::default(),
            },
        );
        self.client.last_profile_id = Some(LOCAL_PROFILE_ID.to_owned());
        self.client.previous_profile_id = Some(LOCAL_PROFILE_ID.to_owned());
        self.client.onboarding_version = ONBOARDING_VERSION;
        Some(LOCAL_PROFILE_ID.to_owned())
    }

    /// 登记一条云档案并返回其 id；已存在同址档案时复用既有 id。
    pub fn upsert_cloud_profile(
        &mut self,
        label: &str,
        http_base: &str,
        ws_base: &str,
        credential: crate::connection::profile::CredentialSource,
    ) -> String {
        self.upsert_cloud_profile_with_candidates(label, http_base, ws_base, Vec::new(), credential)
    }

    /// 登记带多候选端点列表的云档案，已有同主址档案时覆盖更新其候选列表与凭据。
    pub fn upsert_cloud_profile_with_candidates(
        &mut self,
        label: &str,
        http_base: &str,
        ws_base: &str,
        candidates: Vec<String>,
        credential: crate::connection::profile::CredentialSource,
    ) -> String {
        for (id, section) in &mut self.profiles {
            if let EndpointSpec::Cloud {
                http_base: existing,
                ..
            } = &section.meta.spec
                && existing == http_base
            {
                section.meta.label = label.to_owned();
                section.meta.spec =
                    EndpointSpec::cloud_with_candidates(http_base, ws_base, candidates.clone());
                section.meta.credential = credential;
                return id.clone();
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.profiles.insert(
            id.clone(),
            ProfileSection {
                meta: BackendProfile::cloud_with_candidates(
                    label, http_base, ws_base, candidates, credential,
                ),
                projection: ProfileProjection::default(),
            },
        );
        id
    }

    /// 登记零配置穿透档案，已存在同宿主公钥指纹档案时更新其参数与凭据。
    pub fn upsert_tunnel_profile(
        &mut self,
        label: &str,
        spec: EndpointSpec,
        credential: crate::connection::profile::CredentialSource,
    ) -> String {
        if let EndpointSpec::Tunnel {
            host_fingerprint: ref target_fp,
            ..
        } = spec
        {
            for (id, section) in &mut self.profiles {
                if let EndpointSpec::Tunnel {
                    host_fingerprint: existing_fp,
                    ..
                } = &section.meta.spec
                    && existing_fp == target_fp
                {
                    section.meta.label = label.to_owned();
                    section.meta.spec = spec;
                    section.meta.credential = credential;
                    return id.clone();
                }
            }
        }
        let short_id = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(12)
            .collect::<String>();
        let id = format!("tunnel-{short_id}");
        self.profiles.insert(
            id.clone(),
            ProfileSection {
                meta: BackendProfile::tunnel(label, spec, credential),
                projection: ProfileProjection::default(),
            },
        );
        id
    }
}
