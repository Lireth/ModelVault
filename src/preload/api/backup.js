import { invokeValidated, subscribe } from '../core'

/** 备份与导出域 api 切片（schema-backup：zip 备份、模型清单导出，models 命名空间） */
export const backupModelApi = {
  /**
   * 导出模型清单（FN-04）：渲染层按当前筛选结果生成 csv/markdown/json 文本，
   * 主进程弹保存对话框并原子写入；返回 { ok, path, sizeBytes } / { canceled } / { error }
   * @param {{ format: string, content: string, kind?: string }} payload
   *   清单格式、文本内容与种类（kind: 'models' 默认｜'usage' 使用统计——
   *   仅影响对话框标题与默认文件名，O7）
   */
  exportModelList: (payload) =>
    invokeValidated('models:exportModelList', payload),
  /**
   * 导出备份（FEAT-3/FN-08）：设置 + 当前库标注/封面 → zip。
   * options: { mode: 'full'|'selected'|'metadata', ids?: string[] }；
   * 返回 { path, sizeBytes, library, models, covers, mode, partial } / { canceled } / { error }
   * @param {{ mode: string, ids?: string[] }} options 导出选项
   */
  exportBackup: (options) => invokeValidated('models:exportBackup', options),
  /** 从备份恢复（FEAT-3）：zip → 设置 + 指定库，返回 { settingsRestored, libraryRestored? } / { canceled } / { error } */
  importBackup: () => invokeValidated('models:importBackup'),
  /**
   * 订阅备份进度事件（P3-1）：快照 { stage: 'export'|'restore', done, total,
   * finished? }——条目级打包/解压进度，finished=true 为收尾帧（浮条隐藏）
   * @param {(payload: any) => void} listener 事件回调
   */
  onBackupProgress: (listener) => subscribe('models:backupProgress', listener),
}
