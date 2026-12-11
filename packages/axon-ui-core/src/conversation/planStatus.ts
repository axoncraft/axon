/*
 * 计划步骤状态的归一化口径。
 *
 * 渲染（状态点、计数摘要）、计划是否收口的判定与指标条的完成计数共用这一份映射：
 * 同一份计划不能出现「卡片说全绿、指标条还挂着未完成」的两套结论。
 */

/** 步骤状态归类。 */
export type PlanStepKind = 'completed' | 'running' | 'failed' | 'skipped' | 'pending';

/**
 * 步骤状态归类，取值与后端 planUpdate 的状态字符串一致。
 *
 * 与 Rust 侧 `AgentTuiPlanStatus::from_raw` 共用同一张归一表（实时与回放路径都经它），
 * 三端对同一份状态字符串必须给出同一个结论。
 */
export function planStepKind(status: string): PlanStepKind {
  switch (status) {
    case 'completed':
    case 'complete':
    case 'success':
    case 'passed':
      return 'completed';
    case 'running':
    case 'in_progress':
    case 'active':
      return 'running';
    case 'failed':
    case 'error':
    case 'blocked':
      return 'failed';
    case 'skipped':
    case 'cancelled':
    case 'canceled':
      return 'skipped';
    default:
      return 'pending';
  }
}

/**
 * 计划是否已全部收口：所有步骤都是完成态。
 *
 * 计划坞、时间线计划单元与指标条共用这一条判据：计划一旦全部完成就不再是「当前进度」，
 * 留在屏幕上只会变成一句没有信息量的旧结论。空计划不算收口：调用方本就按空计划不渲染。
 */
export function planSettled(steps: readonly { status: string }[]): boolean {
  return steps.length > 0 && steps.every((step) => planStepKind(step.status) === 'completed');
}
