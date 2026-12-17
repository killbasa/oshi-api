use std::collections::HashSet;

use anyhow::Result;
use tokio_cron_scheduler::{Job, JobScheduler};

use crate::{
    config::CONFIG,
    pages, sqlite,
    youtube::{self, videos},
};

pub async fn init_scheduler() -> Result<()> {
    let scheduler = JobScheduler::new().await?;

    // run 30 seconds past every 14th, 29th, 44th and 59th minute
    // min quota usage: 96
    scheduler
        .add(Job::new_async("30 14,29,44,59 * * * *", |_, _| {
            Box::pin(async {
                if let Err(e) = add_missing_channels().await {
                    tracing::error!("failed to add missing channels: {e:#}");
                }

                if let Err(e) = check_new_videos().await {
                    tracing::error!("failed to check new videos: {e:#}");
                }
            })
        })?)
        .await?;

    // run every 5 minutes
    // min quota usage: 288
    scheduler
        .add(Job::new_async("0 0/5 * * * *", |_, _| {
            Box::pin(async {
                if let Err(e) = check_existing_videos().await {
                    tracing::error!("failed to update videos: {e:#}");
                }

                refresh_pages().await;
            })
        })?)
        .await?;

    scheduler.add(Job::new_async("0 * * * * *", |_, _| Box::pin(refresh_pages()))?).await?;

    // 12am, every sunday
    scheduler
        .add(Job::new_async("0 0 0 * * 0", |_, _| {
            Box::pin(async {
                if let Err(e) = update_channels().await {
                    tracing::error!("failed to update channels: {e:#}");
                }
            })
        })?)
        .await?;

    let channel_ids: Vec<String> = CONFIG.oshi.values().cloned().collect();
    sqlite::set_db_enabled_channels(&channel_ids)?;

    add_missing_channels().await?;

    pages::refresh_page(pages::Pages::List).await?;

    scheduler.start().await?;

    tokio::spawn(async {
        if let Err(e) = check_new_videos().await {
            tracing::error!("failed to check new videos: {e:#}");
        }

        refresh_pages().await;
    });

    Ok(())
}

async fn refresh_pages() {
    if let Err(e) = pages::refresh_page(pages::Pages::Root).await {
        tracing::error!("failed to refresh root page: {e:#}");
    }

    if let Err(e) = pages::refresh_page(pages::Pages::List).await {
        tracing::error!("failed to refresh list page: {e:#}");
    }
}

async fn add_missing_channels() -> Result<()> {
    let db_channels = sqlite::get_db_channels()?;

    for (alias, id) in &CONFIG.oshi {
        if db_channels.iter().any(|c| &c.id == id) {
            continue;
        }

        match youtube::channels::get_channel_api(id).await {
            Err(e) => {
                tracing::error!("failed to fetch channel {}: {:#}", alias, e);
            }
            Ok(api_channel) => {
                tracing::info!("adding {} to db", alias);
                sqlite::upsert_db_channel(api_channel.into())?;
            }
        }
    }

    Ok(())
}

async fn check_new_videos() -> Result<()> {
    tracing::info!("checking for new videos");

    let channel_ids = sqlite::get_db_channels()?;
    let mut xml_video_ids = vec![];

    for channel in channel_ids {
        tracing::info!("checking channel {}", channel.name);
        let video_ids = match videos::get_video_ids_xml(&channel.id).await {
            Ok(video_ids) => video_ids,
            Err(e) => {
                tracing::error!(
                    "failed to fetch videos (xml) for channel {}: {:#}",
                    channel.name,
                    e
                );
                continue;
            }
        };

        if video_ids.is_empty() {
            tracing::info!("no videos found (xml) for channel {}", channel.name);
            continue;
        }

        tracing::info!("found {} videos (xml) for channel {}", video_ids.len(), channel.name);
        xml_video_ids.extend(video_ids);
    }

    if xml_video_ids.is_empty() {
        tracing::info!("no videos found (xml)");
        return Ok(());
    }

    match youtube::videos::get_videos_api(&xml_video_ids).await {
        Err(e) => {
            tracing::error!("failed to fetch videos: {:#}", e);
        }
        Ok(api_videos) => {
            if api_videos.is_empty() {
                tracing::info!("no videos found (api)");
                return Ok(());
            }

            tracing::info!("found {} videos (api)", api_videos.len());
            for api_video in &api_videos {
                tracing::debug!("upserting {}", api_video.id);
            }

            sqlite::upsert_db_videos(api_videos.iter().map(|video| video.into()).collect())?;
        }
    };

    Ok(())
}

async fn check_existing_videos() -> Result<()> {
    tracing::info!("checking for updated videos");

    let db_video_ids = sqlite::get_db_unended_video_ids()?;

    if db_video_ids.is_empty() {
        tracing::info!("no videos found (db)");
        return Ok(());
    }

    match youtube::videos::get_videos_api(&db_video_ids).await {
        Err(e) => {
            tracing::error!("failed to fetch videos: {:#}", e);
            Ok(())
        }
        Ok(api_videos) => {
            // Anything the API no longer returns (deleted, privated, no longer a stream) is dropped
            let api_video_ids: HashSet<&str> = api_videos.iter().map(|v| v.id.as_str()).collect();
            let videos_to_delete: Vec<String> = db_video_ids
                .into_iter()
                .filter(|video_id| !api_video_ids.contains(video_id.as_str()))
                .collect();

            tracing::info!("upserting {} videos (api)", api_videos.len());
            for api_video in &api_videos {
                tracing::debug!("upserting {}", api_video.id);
            }

            tracing::info!("deleting {} videos (api)", videos_to_delete.len());
            for video_to_delete in &videos_to_delete {
                tracing::debug!("deleting {}", video_to_delete);
            }

            sqlite::upsert_db_videos(api_videos.iter().map(|video| video.into()).collect())?;
            sqlite::delete_db_videos(&videos_to_delete)?;

            Ok(())
        }
    }
}

async fn update_channels() -> Result<()> {
    tracing::info!("updating channels");

    let channel_ids = sqlite::get_db_channels()?;

    if channel_ids.is_empty() {
        tracing::info!("no channels found in db");
        return Ok(());
    }

    for channel in channel_ids {
        tracing::info!("updating channel {}", channel.name);

        match youtube::channels::get_channel_api(&channel.id).await {
            Err(e) => {
                tracing::error!("failed to fetch channel {}: {:#}", channel.name, e);
            }
            Ok(api_channel) => {
                tracing::debug!("upserting channel {}", api_channel.id);

                sqlite::upsert_db_channel(api_channel.into())?;
            }
        }
    }

    Ok(())
}
