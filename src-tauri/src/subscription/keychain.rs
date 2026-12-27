// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ?????????????????????

use super::*;

// ==================== 密钥链读写 ====================

pub(super) fn keyring_label(provider: &str) -> String {
    format!("{}{}", KEYRING_PREFIX, provider)
}

// Windows Credential Manager 单条凭据上限 2560 字节（UTF-16 编码后），
// OpenAI 的 access token 就有 ~1750 字符，单条存不下。这里把序列化后的
// 凭证按固定字符数切片，分散存到多个条目中：`<label>__meta` 记分片数，
// `<label>__part0..N` 存内容。读取方只认 __meta，写一半不会产生假状态。
pub(super) const CHUNK_CHARS: usize = 600;
// 防御性上限：分片清理/读取时最多追到这个序号，防止异常状态下死循环
pub(super) const MAX_CHUNKS: usize = 64;

pub(super) fn keyring_get(label: &str) -> Result<Option<String>, String> {
    let entry = KeyringEntry::new(KEYRING_APP, label)
        .map_err(|e| format!("打开系统密钥链失败: {}", e))?;
    match entry.get_password() {
        Ok(text) => Ok(Some(text)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("读取系统密钥链失败: {}", e)),
    }
}

pub(super) fn keyring_set(label: &str, value: &str) -> Result<(), String> {
    let entry = KeyringEntry::new(KEYRING_APP, label)
        .map_err(|e| format!("打开系统密钥链失败: {}", e))?;
    entry
        .set_password(value)
        .map_err(|e| format!("写入系统密钥链失败: {}", e))
}

pub(super) fn keyring_delete(label: &str) -> Result<bool, String> {
    let entry = KeyringEntry::new(KEYRING_APP, label)
        .map_err(|e| format!("打开系统密钥链失败: {}", e))?;
    match entry.delete_credential() {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(e) => Err(format!("删除系统密钥链条目失败: {}", e)),
    }
}

pub(super) fn load_credential(provider: &str) -> Result<Option<SubscriptionCredential>, String> {
    let label = keyring_label(provider);
    // 没有 __meta 就是没有连接过（旧版单条格式也不再兼容读取）
    let Some(meta_text) = keyring_get(&format!("{}__meta", label))? else {
        return Ok(None);
    };
    let meta: Value = serde_json::from_str(&meta_text)
        .map_err(|e| format!("订阅凭证元数据解析失败: {}", e))?;
    let parts = meta
        .get("parts")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "订阅凭证元数据缺少 parts 字段".to_string())? as usize;
    if parts == 0 || parts > MAX_CHUNKS {
        return Err("订阅凭证分片数异常".to_string());
    }
    let mut text = String::new();
    for i in 0..parts {
        let chunk = keyring_get(&format!("{}__part{}", label, i))?
            .ok_or_else(|| format!("订阅凭证分片 {} 缺失", i))?;
        text.push_str(&chunk);
    }
    let cred: SubscriptionCredential = serde_json::from_str(&text)
        .map_err(|e| format!("订阅凭证解析失败: {}", e))?;
    Ok(Some(cred))
}

pub(super) fn save_credential(provider: &str, cred: &SubscriptionCredential) -> Result<(), String> {
    let text = serde_json::to_string(cred).map_err(|e| format!("序列化凭证失败: {}", e))?;
    let label = keyring_label(provider);
    // 按字符切片（不按字节），任何 Unicode 内容都不会被切断
    let chunks: Vec<String> = text
        .chars()
        .collect::<Vec<_>>()
        .chunks(CHUNK_CHARS)
        .map(|c| c.iter().collect::<String>())
        .collect();
    // 先写分片、再写 __meta：读取方只认 __meta，中途失败不会留下可读假状态
    for (i, chunk) in chunks.iter().enumerate() {
        keyring_set(&format!("{}__part{}", label, i), chunk)?;
    }
    keyring_set(
        &format!("{}__meta", label),
        &serde_json::json!({ "v": 1, "parts": chunks.len() }).to_string(),
    )?;
    // 旧数据若分片更多，把多出来的分片清掉
    for i in chunks.len()..MAX_CHUNKS {
        if !keyring_delete(&format!("{}__part{}", label, i))? {
            break;
        }
    }
    Ok(())
}

/// 删除密钥链中的凭证（__meta + 全部分片）
pub(super) fn delete_credential(provider: &str) -> Result<(), String> {
    let label = keyring_label(provider);
    keyring_delete(&format!("{}__meta", label))?;
    for i in 0..MAX_CHUNKS {
        if !keyring_delete(&format!("{}__part{}", label, i))? {
            break;
        }
    }
    Ok(())
}

pub(super) fn mask_access(access: &str) -> String {
    if access.len() <= 4 {
        "****".to_string()
    } else {
        format!("…{}", &access[access.len() - 4..])
    }
}

pub(super) fn build_status(provider: &str, cred: Option<SubscriptionCredential>) -> SubscriptionStatus {
    let now = chrono::Utc::now().timestamp_millis();
    let expired = cred
        .as_ref()
        .and_then(|c| c.expires)
        .map_or(false, |e| e < now);
    SubscriptionStatus {
        provider: provider.to_string(),
        name: provider_name(provider).to_string(),
        connected: cred.is_some(),
        source: cred.as_ref().map(|c| c.source.clone()),
        account_id: cred.as_ref().and_then(|c| c.account_id.clone()),
        expires: cred.as_ref().and_then(|c| c.expires),
        expired,
        masked_access: cred.as_ref().map(|c| mask_access(&c.access)),
    }
}
