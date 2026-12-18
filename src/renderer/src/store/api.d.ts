/**
 * window.api 的类型声明（OPT-08）：
 * 结构性派生自 Tauri 兼容层实现（src/renderer/src/api/index.js 的 `api`）——
 * 兼容层增删方法即同步反映到渲染层调用点的类型检查，无需手工维护镜像声明。
 *
 * 方法名与参数签名由派生类型锁定；返回值刻意放宽为 any——兼容层 JSDoc
 * 记录的返回形状是「成功对象 | { error }」联合，渲染层调用点普遍先判 error
 * 再取字段，收紧返回类型会在全量调用点引发联合类型连锁报错。
 * 载荷契约由 Rust `modelvault-ipc` schema 统一校验，通道映射由生成的
 * ipc-contract 驱动（tests/tauriIpcAdapter.test.js 对账锁定）。
 */

/** 任意函数签名（结构映射的基线） */
type ApiFn = (...args: any[]) => any

/**
 * 结构映射：保留域层级与方法名/参数签名，方法返回值放宽为 any。
 */
type ApiShape<T> = {
  [K in keyof T]: T[K] extends ApiFn
    ? (...args: Parameters<T[K]>) => any
    : ApiShape<T[K]>
}

type WindowApi = ApiShape<typeof import('../api/index.js').api>

declare global {
  interface Window {
    api: WindowApi
  }
}

export {}
