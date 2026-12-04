from celery import shared_task

from .approval_service import expire_approval_session


@shared_task(name="tasknexus_feishu.tasks.expire_feishu_approval")
def expire_feishu_approval(session_id: str) -> bool:
    return expire_approval_session(session_id)
