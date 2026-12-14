//! CoreLink implementations for the HTTP Core child and the stdio plugin line.
use crate::core_child::CoreChild;
use crate::http_ipc::http_link;
use crate::stdio_plugins::PluginLink;
use pacer_server_ops::{CoreLink, PluginChannel};

impl CoreLink for CoreChild {
    fn plugin_channel(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<PluginChannel>> + Send + '_>>
    {
        Box::pin(http_link(self))
    }

    fn core_target(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<(u16, String)>> + Send + '_>>
    {
        Box::pin(self.target())
    }
}

impl CoreLink for PluginLink {
    fn plugin_channel(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<PluginChannel>> + Send + '_>>
    {
        Box::pin(async move {
            let ipc = self.as_ipc()?;
            Some((ipc, String::new()))
        })
    }

    fn core_target(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<(u16, String)>> + Send + '_>>
    {
        Box::pin(async { None })
    }
}
