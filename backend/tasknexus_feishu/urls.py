from django.urls import path

from .views import (
    FeishuBoundUsersView,
    FeishuCardCallbackView,
    FeishuLoginStatusView,
    FeishuUsersView,
    FeishuWorkerStatusView,
)

urlpatterns = [
    path("login-status/", FeishuLoginStatusView.as_view(), name="feishu-login-status"),
    path("worker-status/", FeishuWorkerStatusView.as_view(), name="feishu-worker-status"),
    path("bound-users/", FeishuBoundUsersView.as_view(), name="feishu-bound-users"),
    path("users/", FeishuUsersView.as_view(), name="feishu-users"),
    path("card-callback/", FeishuCardCallbackView.as_view(), name="feishu-card-callback"),
]
