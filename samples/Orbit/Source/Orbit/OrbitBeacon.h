#pragma once

#include "GameFramework/Actor.h"
#include "OrbitBeacon.generated.h"

UCLASS()
class ORBIT_API AOrbitBeacon : public AActor
{
    GENERATED_BODY()

public:
    UPROPERTY(EditAnywhere, Category = "Beacon")
    float Radius = 75.0f;

    UFUNCTION(BlueprintPure, Category = "Beacon")
    float GetDiameter() const;
};
