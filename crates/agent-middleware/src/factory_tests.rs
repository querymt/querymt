//! The table lists the built-in factories (moved with them from the kernel's
//! `middleware/factory.rs` tests, task 8.8).

mod tests {
    #[test]
    fn test_registry_has_dedup_check() {
        let types = crate::middleware_table().type_names();
        assert!(types.contains(&"dedup_check"));
    }
}
