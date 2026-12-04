from django.urls import include, path
from rest_framework.routers import DefaultRouter

from .views import FeishuOAuthViewSet

router = DefaultRouter()
router.register(r"", FeishuOAuthViewSet, basename="feishu-oauth")

urlpatterns = [
    path("", include(router.urls)),
]
