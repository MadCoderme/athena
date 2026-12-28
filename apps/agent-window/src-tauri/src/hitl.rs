use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use athena_core::{CoreError, InteractionHandler};
use athena_types::{
    BudgetKind, ExtensionTrustCard, PermissionDecision, PermissionRequest, PlanDecision,
    SkillTrustCard, UserAnswer, UserQuestion,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::state::AppState;

pub const HITL_EVENT_NAME: &str = "athena://hitl-request";

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HitlRequestEvent {
    Permission {
        request_id: String,
        req: PermissionRequest,
    },
    SkillInstall {
        request_id: String,
        card: SkillTrustCard,
    },
    ExtensionInstall {
        request_id: String,
        card: ExtensionTrustCard,
    },
    AskUser {
        request_id: String,
        req: UserQuestion,
    },
    ReviewPlan {
        request_id: String,
        plan_md: String,
        plan_path: String,
    },
    ContinueBudget {
        request_id: String,
        kind: BudgetKind,
        current: String,
        limit: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HitlResponse {
    Permission {
        decision: String,
    },
    PermissionSession {
        pattern: String,
    },
    PermissionDenyReason {
        reason: String,
    },
    AskUser {
        selected_index: Option<usize>,
        text: String,
    },
    ReviewPlan {
        decision: String,
    },
    ReviewPlanRevise {
        feedback: String,
    },
    ContinueBudget {
        proceed: bool,
    },
}

/// Bridges `athena_core::InteractionHandler` to docked inline WebView HITL cards.
pub struct GuiInteractionHandler {
    app: AppHandle,
    state: Arc<AppState>,
}

impl GuiInteractionHandler {
    pub fn new(app: AppHandle, state: Arc<AppState>) -> Self {
        Self { app, state }
    }

    async fn await_decision(
        &self,
        event: HitlRequestEvent,
        request_id: String,
    ) -> Option<HitlResponse> {
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.state.pending_hitl.lock().ok()?;
            map.insert(request_id.clone(), tx);
        }
        if self.app.emit(HITL_EVENT_NAME, &event).is_err() {
            if let Ok(mut map) = self.state.pending_hitl.lock() {
                map.remove(&request_id);
            }
            return None;
        }
        rx.await.ok()
    }
}

fn to_permission_decision(resp: Option<HitlResponse>) -> PermissionDecision {
    match resp {
        Some(HitlResponse::Permission { decision }) if decision == "allow_once" => {
            PermissionDecision::AllowOnce
        }
        Some(HitlResponse::PermissionSession { pattern }) => {
            PermissionDecision::AllowSessionPattern(pattern)
        }
        Some(HitlResponse::PermissionDenyReason { reason }) => {
            PermissionDecision::DenyWithReason(reason)
        }
        _ => PermissionDecision::Deny,
    }
}

#[async_trait]
impl InteractionHandler for GuiInteractionHandler {
    async fn confirm_action(
        &self,
        req: PermissionRequest,
    ) -> Result<PermissionDecision, CoreError> {
        let id = Uuid::new_v4().to_string();
        let ev = HitlRequestEvent::Permission {
            request_id: id.clone(),
            req,
        };
        Ok(to_permission_decision(self.await_decision(ev, id).await))
    }

    async fn confirm_skill_install(
        &self,
        card: SkillTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        let id = Uuid::new_v4().to_string();
        let ev = HitlRequestEvent::SkillInstall {
            request_id: id.clone(),
            card,
        };
        Ok(to_permission_decision(self.await_decision(ev, id).await))
    }

    async fn confirm_extension_install(
        &self,
        card: ExtensionTrustCard,
    ) -> Result<PermissionDecision, CoreError> {
        let id = Uuid::new_v4().to_string();
        let ev = HitlRequestEvent::ExtensionInstall {
            request_id: id.clone(),
            card,
        };
        Ok(to_permission_decision(self.await_decision(ev, id).await))
    }

    async fn ask_user(&self, req: UserQuestion) -> Result<UserAnswer, CoreError> {
        let id = Uuid::new_v4().to_string();
        let ev = HitlRequestEvent::AskUser {
            request_id: id.clone(),
            req,
        };
        Ok(match self.await_decision(ev, id).await {
            Some(HitlResponse::AskUser {
                selected_index,
                text,
            }) => UserAnswer {
                selected_index,
                text,
            },
            _ => UserAnswer {
                selected_index: None,
                text: String::new(),
            },
        })
    }

    async fn review_plan(
        &self,
        plan_md: &str,
        plan_path: &Path,
    ) -> Result<PlanDecision, CoreError> {
        let id = Uuid::new_v4().to_string();
        let ev = HitlRequestEvent::ReviewPlan {
            request_id: id.clone(),
            plan_md: plan_md.to_string(),
            plan_path: plan_path.display().to_string(),
        };
        Ok(match self.await_decision(ev, id).await {
            Some(HitlResponse::ReviewPlan { decision }) if decision == "approve" => {
                PlanDecision::Approve
            }
            Some(HitlResponse::ReviewPlan { decision }) if decision == "edit_in_editor" => {
                PlanDecision::EditInEditor
            }
            Some(HitlResponse::ReviewPlanRevise { feedback }) => PlanDecision::Revise(feedback),
            _ => PlanDecision::Cancel,
        })
    }

    async fn confirm_continue_budget(
        &self,
        kind: BudgetKind,
        current: &str,
        limit: &str,
    ) -> Result<bool, CoreError> {
        let id = Uuid::new_v4().to_string();
        let ev = HitlRequestEvent::ContinueBudget {
            request_id: id.clone(),
            kind,
            current: current.to_string(),
            limit: limit.to_string(),
        };
        Ok(matches!(
            self.await_decision(ev, id).await,
            Some(HitlResponse::ContinueBudget { proceed: true })
        ))
    }
}
