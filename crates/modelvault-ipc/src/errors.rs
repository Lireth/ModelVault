//! 稳定错误码与错误归类（迁移自 `src/shared/error-codes.js`）。
//!
//! 第一阶段只固化错误码常量与最小分类入口；后续按模块迁移时补全
//! `EXACT_MESSAGE_CODES` 与异常分类表，保持与旧实现逐项一致。

pub use crate::result::codes;

/// 旧 `IPC_ERROR_CODES` 的合法值全集。
pub const ALL_CODES: &[&str] = &[
    codes::VALIDATION,
    codes::INVALID_ID,
    codes::NOT_IN_ROOT,
    codes::NOT_FOUND,
    codes::OFFLINE,
    codes::BUSY,
    codes::CONFLICT,
    codes::LIMIT,
    codes::UNSUPPORTED,
    codes::PERMISSION,
    codes::IO,
    codes::NETWORK,
    codes::DISABLED,
    codes::SECURITY,
    codes::CANCELED,
    codes::BUSINESS,
    codes::INTERNAL,
    codes::NOT_IMPLEMENTED,
];

/// 业务未知错误默认归类为 `E_BUSINESS`（与旧 `codeForMessage` 一致）。
pub fn classify_message(message: &str) -> &'static str {
    if message.trim().is_empty() {
        return codes::BUSINESS;
    }
    codes::BUSINESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_codes_are_unique() {
        let mut set = std::collections::HashSet::new();
        for code in ALL_CODES {
            assert!(set.insert(*code), "重复错误码: {code}");
        }
        assert_eq!(set.len(), 18);
    }
}
