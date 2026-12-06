//! 隧道承载的 WebSocket 逻辑流：收发半部与统一的帧类型。

use tokio::sync::mpsc;

use super::tunnel_client::ClientCommand;

/// 经隧道 WebSocket 逻辑流收到的消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelWsFrame {
    /// UTF-8 文本消息。
    Text(String),
    /// 二进制消息。
    Binary(Vec<u8>),
    /// 逻辑流正常关闭。
    Closed,
}

/// 隧道 WebSocket 逻辑流的发送半部。
pub struct TunnelWebSocketSender {
    pub(super) stream_id: u32,
    pub(super) cmd_tx: mpsc::UnboundedSender<ClientCommand>,
}

impl TunnelWebSocketSender {
    /// 发送文本帧。
    ///
    /// # Errors
    ///
    /// 隧道或逻辑流已关闭时返回中文错误。
    pub async fn send_text(&self, text: String) -> Result<(), String> {
        self.cmd_tx
            .send(ClientCommand::SendWsData {
                stream_id: self.stream_id,
                flags: 0,
                data: text.into_bytes(),
            })
            .map_err(|_| "隧道 WebSocket 发送通道已关闭".to_owned())
    }

    /// 发送二进制帧。
    ///
    /// # Errors
    ///
    /// 隧道或逻辑流已关闭时返回中文错误。
    pub async fn send_binary(&self, data: Vec<u8>) -> Result<(), String> {
        self.cmd_tx
            .send(ClientCommand::SendWsData {
                stream_id: self.stream_id,
                flags: 1,
                data,
            })
            .map_err(|_| "隧道 WebSocket 发送通道已关闭".to_owned())
    }

    /// 主动半关闭当前逻辑流；重复调用保持幂等。
    pub async fn close(&self) {
        let _ = self.cmd_tx.send(ClientCommand::CloseStream {
            stream_id: self.stream_id,
        });
    }
}

impl Drop for TunnelWebSocketSender {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(ClientCommand::CloseStream {
            stream_id: self.stream_id,
        });
    }
}

/// 隧道 WebSocket 逻辑流的接收半部。
pub struct TunnelWebSocketReceiver {
    pub(super) inbound_rx: mpsc::Receiver<TunnelWsFrame>,
}

impl TunnelWebSocketReceiver {
    /// 接收下一条逻辑流帧；对端断开或通道结束返回 `None`。
    pub async fn recv(&mut self) -> Option<TunnelWsFrame> {
        self.inbound_rx.recv().await
    }
}

/// 经多路复用隧道承载的双向 WebSocket 逻辑流。
pub struct TunnelWebSocketStream {
    sender: TunnelWebSocketSender,
    receiver: TunnelWebSocketReceiver,
}

impl TunnelWebSocketStream {
    pub(super) fn new(sender: TunnelWebSocketSender, receiver: TunnelWebSocketReceiver) -> Self {
        Self { sender, receiver }
    }

    /// 发送文本帧到远端 WebSocket 端点。
    ///
    /// # Errors
    ///
    /// 隧道或逻辑流已关闭时返回中文错误。
    pub async fn send_text(&self, text: String) -> Result<(), String> {
        self.sender.send_text(text).await
    }

    /// 发送二进制帧到远端 WebSocket 端点。
    ///
    /// # Errors
    ///
    /// 隧道或逻辑流已关闭时返回中文错误。
    pub async fn send_binary(&self, data: Vec<u8>) -> Result<(), String> {
        self.sender.send_binary(data).await
    }

    /// 接收下一条逻辑流帧；对端断开或通道结束返回 `None`。
    pub async fn recv(&mut self) -> Option<TunnelWsFrame> {
        self.receiver.recv().await
    }

    /// 主动半关闭当前逻辑流。
    pub async fn close(&self) {
        self.sender.close().await;
    }

    /// 拆分为可并发读写的发送半部与接收半部。
    pub fn split(self) -> (TunnelWebSocketSender, TunnelWebSocketReceiver) {
        (self.sender, self.receiver)
    }
}
