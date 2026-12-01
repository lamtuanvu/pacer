use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn constructs() {
        let s = McpServer::new(Mode::Planner, "test", CliBackend::new(Mode::Planner, "t"));
        assert!(s.is_ok());
    }
}
