#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| ocdeck::fuzz::annotations(data));
