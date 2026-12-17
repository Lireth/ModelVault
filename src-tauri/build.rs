fn main() {
    // 后续将在此注入签名者证书指纹（__MODELVAULT_SIGNER_THUMBPRINT__ 等价物）
    // 与生成 Tauri 权限/上下文代码。
    tauri_build::build()
}
