//! Generated protobuf modules. Each source set is generated into its own
//! OUT_DIR subtree, so packages with the same name never overwrite each other.

pub mod agent {
    pub mod v1 {
        include!(concat!(env!("OUT_DIR"), "/cursor/agent.v1.rs"));
    }
}

pub mod aiserver {
    pub mod v1 {
        include!(concat!(env!("OUT_DIR"), "/cursor/aiserver.v1.rs"));
    }
}

pub mod localmock {
    pub mod agent {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/localmock/agent.v1.rs"));
        }
    }

    pub mod aiserver {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/localmock/aiserver.v1.rs"));
        }
    }
}

pub mod inference {
    pub mod aiserver {
        pub mod v1 {
            include!(concat!(env!("OUT_DIR"), "/inference/aiserver.v1.rs"));
        }
    }
}
