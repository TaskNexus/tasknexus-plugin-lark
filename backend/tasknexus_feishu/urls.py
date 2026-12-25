from django.urls import path

from .views import (
    FeishuApprovalDefinitionView,
    FeishuApprovalInstanceView,
    FeishuBoundUsersView,
    FeishuCardCallbackView,
    FeishuChatsView,
    FeishuInternalWsAppsView,
    FeishuInternalWsEventView,
    FeishuLoginStatusView,
    FeishuProjectDefaultsView,
    FeishuSendTestCardView,
    FeishuTestConnectionView,
    FeishuUploadAndSendFileView,
    FeishuUsersView,
    FeishuWorkerStatusView,
)

urlpatterns = [
    path("login-status/", FeishuLoginStatusView.as_view(), name="feishu-login-status"),
    path("worker-status/", FeishuWorkerStatusView.as_view(), name="feishu-worker-status"),
    path("bound-users/", FeishuBoundUsersView.as_view(), name="feishu-bound-users"),
    path("users/", FeishuUsersView.as_view(), name="feishu-users"),
    path("chats/", FeishuChatsView.as_view(), name="feishu-chats"),
    path("project-defaults/", FeishuProjectDefaultsView.as_view(), name="feishu-project-defaults"),
    path("test-connection/", FeishuTestConnectionView.as_view(), name="feishu-test-connection"),
    path("send-test-card/", FeishuSendTestCardView.as_view(), name="feishu-send-test-card"),
    path("send-file/", FeishuUploadAndSendFileView.as_view(), name="feishu-send-file"),
    path(
        "approvals/definitions/<str:approval_code>/",
        FeishuApprovalDefinitionView.as_view(),
        name="feishu-approval-definition",
    ),
    path(
        "approvals/instances/",
        FeishuApprovalInstanceView.as_view(),
        name="feishu-approval-instance-create",
    ),
    path(
        "approvals/instances/<str:instance_code>/",
        FeishuApprovalInstanceView.as_view(),
        name="feishu-approval-instance-detail",
    ),
    path("card-callback/", FeishuCardCallbackView.as_view(), name="feishu-card-callback"),
    path(
        "card-callback/<int:project_id>/",
        FeishuCardCallbackView.as_view(),
        name="feishu-project-card-callback",
    ),
    path("events/", FeishuCardCallbackView.as_view(), name="feishu-events"),
    path(
        "events/<int:project_id>/",
        FeishuCardCallbackView.as_view(),
        name="feishu-project-events",
    ),
    path("internal/ws-apps/", FeishuInternalWsAppsView.as_view(), name="feishu-internal-ws-apps"),
    path("internal/ws-event/", FeishuInternalWsEventView.as_view(), name="feishu-internal-ws-event"),
]
